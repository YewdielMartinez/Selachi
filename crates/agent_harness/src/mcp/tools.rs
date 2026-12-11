//! `tools/call` handlers. Every handler returns a [`ToolOutput`]: structured JSON plus a short text
//! summary. Refusals of the harness become MCP tool errors (`isError: true`) that carry the stable
//! refusal `code` and the reason, so the calling model can adapt (lower the permission, pick another
//! agent, wait for the budget) instead of retrying blindly.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::agents::{list_agents, ModelsMode};
use crate::apply::{ApplyPlan, Confirmation, Risk};
use crate::approvals::{ApprovalBroker, ApprovalRequest, Decision, PipeBroker, PROTOCOL_VERSION};
use crate::output::{cap_chars, diff_stat_of, RunResult, RunStatus};
use crate::policy::{Caller, Permission};
use crate::run::Harness;

use super::runs::{self, Spec, Started};
use super::{schema, CallState};

/// Longest diff returned in one call.
pub const MAX_DIFF_CHARS: usize = 200_000;
/// `tool` name of the confirmation request sent to the Selachi window for `apply_changes`
/// (the window tells it apart from an agent's own tool approvals by this name).
pub const APPLY_TOOL: &str = "selachi:apply_changes";

/// What a tool call produced.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub is_error: bool,
    /// Short human summary (also what a client that ignores `structuredContent` shows the model).
    pub text: String,
    pub structured: Value,
}

impl ToolOutput {
    fn ok(text: impl Into<String>, structured: Value) -> ToolOutput {
        ToolOutput {
            is_error: false,
            text: text.into(),
            structured,
        }
    }
    pub fn error(text: impl Into<String>) -> ToolOutput {
        let text = text.into();
        ToolOutput {
            is_error: true,
            structured: json!({"error": text}),
            text,
        }
    }
}

/// Everything a call needs besides its arguments.
pub struct Ctx {
    pub caller: Caller,
}

impl Ctx {
    pub fn from_env() -> Ctx {
        let mut caller = Caller::from_env();
        caller.channel = "mcp".into();
        Ctx { caller }
    }

    /// A fresh harness per call: it only reads files (config, registry), so it always sees the user's latest
    /// `[delegation]` settings, and nothing is shared between concurrent calls.
    fn harness(&self) -> Result<Harness, String> {
        let b = Harness::builder().caller(self.caller.clone());
        crate::fake::apply_env(b)?.build()
    }
}

/// Dispatch. `None` = no such tool (a protocol error, not a tool error).
pub fn call(ctx: &Ctx, name: &str, args: Value, state: &CallState) -> Option<ToolOutput> {
    let schema = schema::input_schema(name)?;
    let args = if args.is_null() { json!({}) } else { args };
    if let Err(e) = schema::validate(&schema, &args) {
        return Some(ToolOutput::error(format!(
            "invalid arguments for {name}: {e}"
        )));
    }
    let h = match ctx.harness() {
        Ok(h) => h,
        Err(e) => return Some(ToolOutput::error(e)),
    };
    let s = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
    let b = |k: &str| args.get(k).and_then(Value::as_bool).unwrap_or(false);
    Some(match name {
        "list_agents" => list(
            &h,
            match (b("models"), b("refresh")) {
                (false, _) => ModelsMode::Off,
                (true, false) => ModelsMode::Cached,
                (true, true) => ModelsMode::Refresh,
            },
        ),
        "list_profiles" => list_profiles(&h, s("cwd").as_deref()),
        "run_agent" => run_agent(&h, &args, state),
        "agent_status" => with_transcript(
            &h,
            &args,
            status(&h, &s("run_id").unwrap_or_default()),
        ),
        "agent_result" => with_transcript(
            &h,
            &args,
            result(&h, &s("run_id").unwrap_or_default()),
        ),
        "cancel_agent" => cancel(&h, &s("run_id").unwrap_or_default()),
        "get_diff" => diff(&h, &s("run_id").unwrap_or_default(), b("stat")),
        "apply_changes" => apply_changes(&h, &s("run_id").unwrap_or_default()),
        "list_teams" => list_teams(&h, s("cwd").as_deref()),
        "run_team" => run_team(&h, &args, state),
        "team_status" => team_status(&h, &s("team_run_id").unwrap_or_default()),
        "cancel_team" => cancel_team(&h, &s("team_run_id").unwrap_or_default()),
        "run_plan" => run_plan(&h, &args),
        "plan_status" => plan_status(&h, &s("plan_id").unwrap_or_default()),
        "cancel_plan" => cancel_plan(&h, &s("plan_id").unwrap_or_default()),
        "list_plans" => list_plans(&h),
        "report_problem" => report_problem(&h, &args),
        "list_problems" => list_problems(&h, &args),
        _ => return None,
    })
}

fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

fn list(h: &Harness, models: ModelsMode) -> ToolOutput {
    let list = list_agents(
        h.config(),
        h.caller(),
        h.usage_probe().as_ref(),
        h.data_dir(),
        models,
    );
    ToolOutput::ok(list.to_text(), to_value(&list))
}

/// `list_profiles`: every usable profile with the permission it would really get for this caller.
fn list_profiles(h: &Harness, cwd: Option<&str>) -> ToolOutput {
    let root = match cwd {
        Some(c) => match std::fs::canonicalize(c) {
            Ok(p) => Some(PathBuf::from(store::paths::clean_display(
                &p.to_string_lossy(),
            ))),
            Err(e) => {
                return ToolOutput::error(format!("cwd {c} is not an existing directory: {e}"))
            }
        },
        None => None,
    };
    let lib = h.library(root.as_deref());
    if !lib.settings.enabled {
        return ToolOutput::ok(
            "agent profiles are turned off ([agent_profiles] enabled = false); use run_agent with an explicit agent",
            json!({"profiles": [], "errors": [], "enabled": false}),
        );
    }
    let listing = lib.list();
    let cap = h
        .caller()
        .permission
        .min(h.config().max_permission.min(Permission::AcceptEdits));
    let profiles: Vec<Value> = listing
        .profiles
        .iter()
        .map(|p| {
            let mut v = p.to_value(false);
            let wanted = p.permission.unwrap_or(Permission::ReadOnly);
            v["effective_permission"] = json!(wanted.min(cap).as_str());
            v
        })
        .collect();
    let errors: Vec<Value> = listing
        .errors
        .iter()
        .map(|e| json!({"path": store::paths::clean_display(&e.path.to_string_lossy()), "problems": e.problems}))
        .collect();
    let text = if listing.profiles.is_empty() {
        format!(
            "no profiles found; run_agent works with an explicit agent.{}",
            if listing.errors.is_empty() {
                String::new()
            } else {
                format!(" ({} profile file(s) have errors)", listing.errors.len())
            }
        )
    } else {
        let mut s = String::from("profiles (pass the name as `profile` to run_agent):\n");
        for (p, v) in listing.profiles.iter().zip(&profiles) {
            s.push_str(&format!(
                "- {} [{}]: {} (agent {}, permission {}{}{})\n",
                p.name,
                p.scope.as_str(),
                if p.description.is_empty() {
                    "(no description)"
                } else {
                    &p.description
                },
                p.agent,
                v["effective_permission"].as_str().unwrap_or("read-only"),
                if p.worktree { ", worktree" } else { "" },
                match p.output_format {
                    crate::profiles::OutputFormat::Text => String::new(),
                    f => format!(", output {}", f.as_str()),
                }
            ));
        }
        s
    };
    ToolOutput::ok(
        text,
        json!({"profiles": profiles, "errors": errors, "enabled": true,
               "caller_permission": h.caller().permission.as_str()}),
    )
}

/// The text a model reads for a run result (the CLI's rendering without its CLI-only hint).
fn run_text(r: &RunResult) -> String {
    let text = r.to_text();
    let mut out: Vec<&str> = text
        .lines()
        .filter(|l| !l.starts_with("next: selachi-agent"))
        .collect();
    if r.worktree_path.is_some() && r.status == RunStatus::Done && !r.files_changed.is_empty() {
        out.push(
            "next: get_diff to review, apply_changes to bring the changes in (the user confirms)",
        );
    }
    out.join("\n")
}

fn run_output(r: &RunResult) -> ToolOutput {
    let mut structured = to_value(r);
    let text = match (r.status, r.code) {
        (RunStatus::Refused, code) => {
            let code = code
                .map(|c| to_value(&c).as_str().unwrap_or("refused").to_string())
                .unwrap_or_else(|| "refused".into());
            format!(
                "refused ({code}): {}",
                r.reason.as_deref().unwrap_or("no reason given")
            )
        }
        _ => run_text(r),
    };
    if let Some(o) = structured.as_object_mut() {
        o.insert("async".into(), Value::Bool(false));
    }
    ToolOutput {
        is_error: r.status != RunStatus::Done,
        text,
        structured,
    }
}

fn run_agent(h: &Harness, args: &Value, state: &CallState) -> ToolOutput {
    let get = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
    let approvals = match get("approvals").filter(|a| !a.trim().is_empty()) {
        None => None,
        Some(a) => match crate::approval_policy::ApprovalMode::parse(&a) {
            Some(m) => Some(m),
            None => {
                return ToolOutput::error(format!(
                "invalid arguments for run_agent: approvals = {a:?} must be ask, allowlist or auto"
            ))
            }
        },
    };
    let spec = Spec {
        agent: get("agent").filter(|a| !a.trim().is_empty()),
        profile: get("profile").filter(|p| !p.trim().is_empty()),
        prompt: get("prompt").unwrap_or_default(),
        cwd: PathBuf::from(get("cwd").unwrap_or_default()),
        model: get("model").filter(|m| !m.trim().is_empty()),
        effort: get("effort").filter(|m| !m.trim().is_empty()),
        wait_for_background: args.get("wait_for_background").and_then(Value::as_bool),
        // not given: the profile's permission applies (read-only without a profile)
        permission: get("permission"),
        worktree: args
            .get("worktree")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        timeout_s: args.get("timeout_s").and_then(Value::as_u64),
        budget_tokens: args.get("budget_tokens").and_then(Value::as_u64),
        approvals,
        allowed_commands: Vec::new(),
        background: args.get("async").and_then(Value::as_bool).unwrap_or(false),
        continue_from: get("continue_from").filter(|c| !c.trim().is_empty()),
        cancel_previous: args
            .get("cancel_previous")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    if spec.agent.is_none() && spec.profile.is_none() && spec.continue_from.is_none() {
        return ToolOutput::error(
            "invalid arguments for run_agent: `agent` is required unless `profile` is given (see list_profiles)",
        );
    }
    match runs::start(&spec, state, h.registry()) {
        Ok(Started::Finished(r)) => run_output(&r),
        Ok(Started::Background { run_id }) => ToolOutput::ok(
            format!("run {run_id} started in the background; poll with agent_status / agent_result (cancel_agent stops it)"),
            json!({
                "run_id": run_id,
                "status": "running",
                "async": true,
                "agent": spec.agent,
                "profile": spec.profile,
                "model": spec.model,
                "permission": spec.permission,
                "continued_from": spec.continue_from,
            }),
        ),
        Err(e) => ToolOutput::error(e),
    }
}

/// Adds the latest `events` events of the run's transcript when the caller asked for them.
fn with_transcript(h: &Harness, args: &Value, mut o: ToolOutput) -> ToolOutput {
    let Some(n) = args.get("events").and_then(Value::as_u64) else {
        return o;
    };
    let Some(id) = args.get("run_id").and_then(Value::as_str) else {
        return o;
    };
    if o.is_error {
        return o;
    }
    let (value, text) = crate::transcript::latest_json(&h.registry().events_file(id), n as usize);
    if let Some(obj) = o.structured.as_object_mut() {
        obj.insert("transcript".into(), value);
        obj.insert("transcript_text".into(), Value::String(text.clone()));
    }
    if !text.trim().is_empty() {
        o.text.push_str("
Transcript (latest events):
");
        o.text.push_str(&text);
    }
    o
}

fn status(h: &Harness, id: &str) -> ToolOutput {
    match h.status(id) {
        Ok(s) => ToolOutput::ok(s.to_text(), to_value(&s)),
        Err(e) => ToolOutput::error(e),
    }
}

fn result(h: &Harness, id: &str) -> ToolOutput {
    let rec = match h.record(id) {
        Ok(r) => r,
        Err(e) => return ToolOutput::error(e),
    };
    if !rec.status.is_final() {
        return ToolOutput::ok(
            format!("run {id} is still running; call agent_result again later or use agent_status"),
            json!({"run_id": id, "status": "running", "agent": rec.agent}),
        );
    }
    match h.result(id) {
        // the result of a finished run is information, not a tool failure: only `run_agent` marks a
        // non-"done" outcome as an error
        Ok(r) => {
            // the delegated agent cannot call Selachi tools: keep what it reported in its final text
            crate::problems::capture_run(h.data_dir(), id, r.agent.as_deref(), &r.summary);
            let mut o = run_output(&r);
            o.is_error = false;
            let entries = crate::problems::for_run(h.data_dir(), id);
            attach_problems(&mut o, &entries);
            o
        }
        Err(e) => ToolOutput::error(e),
    }
}

/// Adds `problems` to the structured result and to the text, when there are any.
fn attach_problems(o: &mut ToolOutput, entries: &[crate::problems::ProblemReport]) {
    if entries.is_empty() {
        return;
    }
    if let Some(v) = crate::problems::as_json(entries) {
        if let Some(obj) = o.structured.as_object_mut() {
            obj.insert("problems".into(), v);
        }
        o.text.push_str("\nProblemas del entorno:\n");
        o.text.push_str(&crate::problems::to_text(entries));
    }
}

fn cancel(h: &Harness, id: &str) -> ToolOutput {
    match h.cancel(id) {
        Ok(out) => {
            let mut v = to_value(&out);
            if let Some(o) = v.as_object_mut() {
                o.insert("run_id".into(), json!(id));
            }
            let text = match &out {
                crate::control::CancelOutcome::AlreadyFinished { status } => {
                    format!("run {id} had already finished ({})", status.as_str())
                }
                crate::control::CancelOutcome::Cancelled => format!("run {id} cancelled"),
                crate::control::CancelOutcome::Killed => {
                    format!("run {id} cancelled (its runner had to be killed)")
                }
            };
            ToolOutput::ok(text, v)
        }
        Err(e) => ToolOutput::error(e),
    }
}

fn diff(h: &Harness, id: &str, stat_only: bool) -> ToolOutput {
    let raw = match h.diff(id) {
        Ok(d) => d,
        Err(e) => return ToolOutput::error(e),
    };
    let stat = diff_stat_of(&raw);
    if stat_only {
        let text = if stat.text.is_empty() {
            "no changes".to_string()
        } else {
            stat.text.clone()
        };
        return ToolOutput::ok(text, json!({"run_id": id, "diff_stat": stat}));
    }
    // what is shown is redacted; `apply` uses the exact patch
    let shown = store::redact(&raw).text;
    let truncated = shown.chars().count() > MAX_DIFF_CHARS;
    let diff = cap_chars(&shown, MAX_DIFF_CHARS);
    let text = if diff.trim().is_empty() {
        "no changes".to_string()
    } else {
        diff.clone()
    };
    ToolOutput::ok(
        text,
        json!({"run_id": id, "diff": diff, "truncated": truncated, "diff_stat": stat}),
    )
}

/// How to apply from a terminal (`<exe> apply <id>`), with the executable quoted.
fn terminal_command(id: &str) -> String {
    let exe = runs::agent_exe().ok();
    match exe {
        Some(p) => format!("\"{}\" apply {id}", p.display()),
        None => format!("selachi-agent apply {id}"),
    }
}

fn approval_request(h: &Harness, plan: &ApplyPlan) -> Option<ApprovalRequest> {
    let rec = h.record(&plan.run_id).ok()?;
    Some(ApprovalRequest {
        v: PROTOCOL_VERSION,
        request_id: format!("apply-{}-{}", plan.run_id, chat_core::now_ms()),
        run_id: plan.run_id.clone(),
        thread_id: rec.thread_id,
        parent_thread_id: rec.parent_thread_id,
        agent: rec.agent,
        tool: APPLY_TOOL.into(),
        detail: cap_chars(&plan.to_text(), 4000),
        permission: rec.permission,
        depth: rec.depth,
        timeout_secs: h.config().approval_timeout_secs,
    })
}

/// `apply_changes`: never silent. Plan only, unless a Selachi window is reachable on the approvals pipe and
/// its user presses allow (a normal-risk plan only; deny on timeout or any failure).
fn apply_changes(h: &Harness, id: &str) -> ToolOutput {
    apply_with(h, id, &PipeBroker::for_current_user(), None)
}

/// [`apply_changes`] with the pipe broker injected (`None` ping = ask the broker's own `ping`).
pub fn apply_with(
    h: &Harness,
    id: &str,
    pipe: &PipeBroker,
    gui_reachable: Option<bool>,
) -> ToolOutput {
    let mut plan = match h.apply_plan(id) {
        Ok(p) => p,
        Err(e) => return ToolOutput::error(e),
    };
    plan.dry_run = true;
    let command = terminal_command(id);
    let plan_json = to_value(&plan);
    let pending = |why: &str| {
        let mut v = json!({
            "run_id": id,
            "applied": false,
            "confirmation": "required",
            "how_to_confirm": format!("the user confirms in the Selachi window or runs: {command}"),
            "plan": plan_json,
        });
        if let Some(o) = v.as_object_mut() {
            o.insert("note".into(), json!(why));
        }
        v
    };

    if plan.already_applied {
        return ToolOutput::ok(
            format!("run {id} was already applied; nothing to do"),
            pending("already applied"),
        );
    }
    if !plan.can_apply {
        let why = plan.conflict.clone().unwrap_or_else(|| {
            if plan.empty {
                "nothing to apply".into()
            } else {
                "cannot be applied".into()
            }
        });
        return ToolOutput::ok(
            format!("NOT applied: {why}\n\n{}", plan.to_text()),
            pending(&why),
        );
    }
    if plan.risk == Risk::Full {
        let why = format!(
            "full-risk changes need a person at a terminal: {}",
            plan.risk_reasons.join("; ")
        );
        return ToolOutput::ok(
            format!(
                "NOT applied. {why}\nAsk the user to review and run: {command}\n\n{}",
                plan.to_text()
            ),
            pending(&why),
        );
    }

    let reachable = gui_reachable.unwrap_or_else(|| pipe.ping());
    if reachable {
        if let Some(req) = approval_request(h, &plan) {
            let verdict = pipe.decide(&req);
            match verdict.decision {
                Decision::Allow
                | Decision::Always
                | Decision::AlwaysRun
                | Decision::AlwaysProfile
                    if verdict.forwarded =>
                {
                    return match h.apply(id, Confirmation::Gui) {
                        Ok(report) => ToolOutput::ok(
                            format!(
                                "APPLIED {} file(s) to {} after the user confirmed in Selachi",
                                report.files.len(),
                                report.target
                            ),
                            json!({"run_id": id, "applied": true, "confirmed_by": "selachi_window", "report": to_value(&report)}),
                        ),
                        Err(e) => ToolOutput::error(format!(
                            "the user confirmed but the apply failed: {e}"
                        )),
                    };
                }
                _ => {
                    let why = verdict
                        .reason
                        .unwrap_or_else(|| "the user denied it in Selachi".into());
                    let mut v = pending(&why);
                    if let Some(o) = v.as_object_mut() {
                        o.insert("denied".into(), json!(true));
                    }
                    return ToolOutput::ok(
                        format!("NOT applied: {why}\nThe user can still run: {command}"),
                        v,
                    );
                }
            }
        }
    }
    ToolOutput::ok(
        format!(
            "NOT applied (apply_changes never applies silently). The user must confirm: open the run in Selachi, or run\n  {command}\n\n{}",
            plan.to_text()
        ),
        pending("no Selachi window is reachable to confirm; showing the plan only"),
    )
}

// ---------------------------------------------------------------------------
// Teams (ola 11)
// ---------------------------------------------------------------------------

fn team_library(h: &Harness, cwd: Option<&str>) -> Result<crate::teams::TeamLibrary, String> {
    let root = match cwd {
        Some(c) => match std::fs::canonicalize(c) {
            Ok(p) => Some(PathBuf::from(store::paths::clean_display(
                &p.to_string_lossy(),
            ))),
            Err(e) => return Err(format!("cwd {c} is not an existing directory: {e}")),
        },
        None => None,
    };
    Ok(crate::teams::cli::library_for(h, root.as_deref()))
}

/// `list_teams`: every usable team with its roles and the permission each would really get for this caller.
fn list_teams(h: &Harness, cwd: Option<&str>) -> ToolOutput {
    let lib = match team_library(h, cwd) {
        Ok(x) => x,
        Err(e) => return ToolOutput::error(e),
    };
    let listing = lib.list();
    let cap = h
        .caller()
        .permission
        .min(h.config().max_permission.min(Permission::AcceptEdits));
    let role_value = |r: &crate::teams::Role| {
        let mut v = r.to_value();
        let wanted = r.permission.unwrap_or(Permission::ReadOnly);
        v["effective_permission"] = json!(wanted.min(cap).as_str());
        v
    };
    let mut teams: Vec<Value> = Vec::new();
    let mut text = String::new();
    for t in &listing.teams {
        let mut v = t.to_value();
        if let Ok(rt) = crate::teams::resolve(t, &listing.roles) {
            v["role_details"] = Value::Array(rt.roles.iter().map(role_value).collect());
            v["synthesizer_role"] = rt
                .synthesizer
                .as_ref()
                .map(role_value)
                .unwrap_or(Value::Null);
            text.push_str(&format!(
                "- {} [{}, {}]: {} (roles: {}{})\n",
                t.name,
                t.scope.as_str(),
                t.mode.as_str(),
                if t.description.is_empty() {
                    "(no description)"
                } else {
                    &t.description
                },
                rt.roles
                    .iter()
                    .map(|r| r.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                rt.synthesizer
                    .as_ref()
                    .map(|s| format!("; synthesis by {}", s.label))
                    .unwrap_or_default()
            ));
            v["usable"] = json!(true);
        } else {
            v["usable"] = json!(false);
        }
        teams.push(v);
    }
    let errors: Vec<Value> = listing
        .errors
        .iter()
        .map(|e| json!({"path": store::paths::clean_display(&e.path.to_string_lossy()), "problems": e.problems}))
        .collect();
    let text = if listing.teams.is_empty() {
        "no teams found; run_agent works with a single agent or profile.".to_string()
    } else {
        format!("teams (pass the name as `team` to run_team):\n{text}")
    };
    ToolOutput::ok(
        text,
        json!({"teams": teams, "errors": errors, "caller_permission": h.caller().permission.as_str()}),
    )
}

fn run_team(h: &Harness, args: &Value, state: &CallState) -> ToolOutput {
    let get = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
    let cwd = get("cwd").unwrap_or_default();
    let team = get("team").unwrap_or_default();
    // fail early and clearly, before a process is started
    let lib = match team_library(h, Some(&cwd)) {
        Ok(x) => x,
        Err(e) => return ToolOutput::error(e),
    };
    if let Err(e) = lib.find(&team) {
        return ToolOutput::error(e);
    }
    let spec = super::teams::TeamSpec {
        team,
        task: get("task").unwrap_or_default(),
        cwd: PathBuf::from(cwd),
        files: args.get("files").and_then(Value::as_array).map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .map(|s| s.trim().replace('\\', "/"))
                .filter(|s| !s.is_empty())
                .collect()
        }),
        all: args.get("all").and_then(Value::as_bool).unwrap_or(false),
        budget_tokens: args.get("budget_tokens").and_then(Value::as_u64),
        background: args.get("async").and_then(Value::as_bool).unwrap_or(false),
    };
    match super::teams::start(&spec, state, h.registry()) {
        Ok(super::teams::TeamStarted::Finished(rec)) => team_output(&rec, false),
        Ok(super::teams::TeamStarted::Background { team_run_id }) => ToolOutput::ok(
            format!("team run {team_run_id} started in the background; poll with team_status (cancel_team stops it)"),
            json!({"team_run_id": team_run_id, "status": "running", "async": true, "team": spec.team}),
        ),
        Err(e) => ToolOutput::error(e),
    }
}

fn team_output(rec: &crate::teams::TeamRecord, info_only: bool) -> ToolOutput {
    let mut structured = to_value(rec);
    if let Some(o) = structured.as_object_mut() {
        o.insert("async".into(), Value::Bool(false));
    }
    ToolOutput {
        is_error: !info_only
            && matches!(
                rec.status,
                crate::teams::TeamStatus::Error | crate::teams::TeamStatus::Cancelled
            ),
        text: rec.to_text(),
        structured,
    }
}

fn team_status(h: &Harness, id: &str) -> ToolOutput {
    match h.registry().load_team(id) {
        Ok(rec) => {
            let run_ids: Vec<String> = rec
                .entries
                .iter()
                .filter_map(|e| e.run_id.clone())
                .collect();
            for e in &rec.entries {
                if let Some(summary) = e.summary.as_deref().filter(|s| !s.trim().is_empty()) {
                    crate::problems::capture_team(
                        h.data_dir(),
                        &rec.team_run_id,
                        &e.role,
                        e.run_id.as_deref(),
                        e.agent.as_deref(),
                        summary,
                    );
                }
            }
            let mut o = team_output(&rec, true);
            let entries = crate::problems::merge(
                crate::problems::for_team(h.data_dir(), &rec.team_run_id),
                crate::problems::for_runs(h.data_dir(), &run_ids),
            );
            attach_problems(&mut o, &entries);
            o
        }
        Err(e) => ToolOutput::error(e),
    }
}

fn cancel_team(h: &Harness, id: &str) -> ToolOutput {
    let rec = match h.registry().load_team(id) {
        Ok(r) => r,
        Err(e) => return ToolOutput::error(e),
    };
    if rec.status.is_final() {
        return ToolOutput::ok(
            format!(
                "team run {id} had already finished ({})",
                rec.status.as_str()
            ),
            json!({"team_run_id": id, "outcome": "already_finished", "status": rec.status.as_str()}),
        );
    }
    if let Err(e) = h.registry().request_team_cancel(id) {
        return ToolOutput::error(format!("cannot request the cancellation: {e}"));
    }
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut now = rec;
    while std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if let Ok(r) = h.registry().load_team(id) {
            now = r;
            if now.status.is_final() {
                break;
            }
        }
    }
    let outcome = if now.status.is_final() {
        "cancelled"
    } else {
        "requested"
    };
    ToolOutput::ok(
        format!("team run {id}: {outcome} ({})", now.status.as_str()),
        json!({"team_run_id": id, "outcome": outcome, "status": now.status.as_str()}),
    )
}

// ---------------------------------------------------------------------------
// Plans (batch 4)
// ---------------------------------------------------------------------------

/// `run_plan`: create the draft record (and its stored definition), then start it in a detached
/// `selachi-agent plan start <id>` child. Always asynchronous: the id is returned at once. Never
/// applies anything.
fn run_plan(h: &Harness, args: &Value) -> ToolOutput {
    let get = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
    let project_s = match get("project") {
        Some(p) if !p.trim().is_empty() => p,
        _ => return ToolOutput::error("invalid arguments for run_plan: `project` is required"),
    };
    let project = match std::fs::canonicalize(&project_s) {
        Ok(p) => PathBuf::from(store::paths::clean_display(&p.to_string_lossy())),
        Err(e) => {
            return ToolOutput::error(format!(
                "project {project_s} is not an existing directory: {e}"
            ))
        }
    };
    let inline = args.get("plan").filter(|v| !v.is_null());
    let path = get("path").filter(|p| !p.trim().is_empty());
    let (file_plan, label) = match (inline, path.clone()) {
        (Some(_), Some(_)) => {
            return ToolOutput::error(
                "invalid arguments for run_plan: give `plan` or `path`, not both",
            )
        }
        (None, None) => {
            return ToolOutput::error(
                "invalid arguments for run_plan: `plan` or `path` is required",
            )
        }
        (Some(v), None) => match serde_json::from_value::<crate::plan::PlanFile>(v.clone()) {
            Ok(f) => (f, "mcp:plan".to_string()),
            Err(e) => return ToolOutput::error(format!("invalid `plan` object: {e}")),
        },
        (None, Some(p)) => {
            let path = PathBuf::from(&p);
            match crate::plan::PlanFile::parse_file(&path) {
                Ok(f) => (f, p),
                Err(e) => return ToolOutput::error(e.to_string()),
            }
        }
    };
    let plan = match file_plan.validate(Path::new(&label), &|name| {
        h.library(Some(&project)).find(name).is_ok()
    }) {
        Ok(p) => p,
        Err(e) => return ToolOutput::error(e.to_string()),
    };
    let dir = crate::plan::record::plans_dir(h.registry());
    let id = crate::plan::record::new_id(&dir);
    let rec = crate::plan::record::PlanRecord::from_plan(
        &plan,
        &project,
        id.clone(),
        path.map(PathBuf::from),
        &|name| {
            h.library(Some(&project))
                .find(name)
                .ok()
                .map(|p| crate::plan::ProfileView {
                    agent: p.agent,
                    model: p.model,
                    permission: p.permission.unwrap_or(Permission::ReadOnly),
                    worktree: p.worktree,
                    write_scope: p.write_scope,
                    checks: p.checks,
                    memory: p.memory,
                })
        },
    );
    if let Err(e) = crate::plan::record::save(&dir, &rec) {
        return ToolOutput::error(format!("cannot write the plan record: {e}"));
    }
    if let Err(e) = crate::plan::record::save_spec(&dir, &id, &file_plan) {
        return ToolOutput::error(format!("cannot write the plan definition: {e}"));
    }
    let start = args.get("start").and_then(Value::as_bool).unwrap_or(true);
    if !start {
        return ToolOutput::ok(
            format!(
                "plan {id} validated and saved in draft ({} task(s)); start it with `selachi-agent plan start {id}`",
                plan.tasks.len()
            ),
            json!({
                "plan_id": id,
                "status": "draft",
                "async": true,
                "name": plan.name,
                "tasks": plan.tasks.len(),
                "project": project,
            }),
        );
    }
    match crate::plan::cli::spawn_start(&id) {
        Ok(pid) => ToolOutput::ok(
            format!(
                "plan {id} started in the background (pid {pid}); poll with plan_status (cancel_plan stops it). \
                 Nothing is applied: the user must review and run `selachi-agent plan apply {id}` to bring the changes in."
            ),
            json!({
                "plan_id": id,
                "status": "running",
                "async": true,
                "pid": pid,
                "name": plan.name,
                "tasks": plan.tasks.len(),
                "project": project,
            }),
        ),
        Err(e) => {
            let mut rec = rec;
            rec.status = crate::plan::record::PlanStatus::Failed;
            rec.reason = Some(e.clone());
            rec.ended_at = Some(crate::plan::record::now_rfc3339());
            let _ = crate::plan::record::save(&dir, &rec);
            ToolOutput::error(e)
        }
    }
}

fn plan_status(h: &Harness, id: &str) -> ToolOutput {
    match crate::plan::record::load(&crate::plan::record::plans_dir(h.registry()), id) {
        Ok(rec) => {
            let mut run_ids: Vec<String> = Vec::new();
            for t in &rec.tasks {
                if let Some(id) = t.last_attempt().and_then(|a| a.run_id.clone()) {
                    run_ids.push(id);
                }
                if let Some(summary) = t.summary.as_deref().filter(|s| !s.trim().is_empty()) {
                    let run_id = t.last_attempt().and_then(|a| a.run_id.as_deref());
                    crate::problems::capture_plan(
                        h.data_dir(),
                        &rec.id,
                        &t.id,
                        run_id,
                        t.agent.as_deref(),
                        summary,
                    );
                }
            }
            let mut o = ToolOutput::ok(rec.to_text(), to_value(&rec));
            let entries = crate::problems::merge(
                crate::problems::for_plan(h.data_dir(), &rec.id),
                crate::problems::for_runs(h.data_dir(), &run_ids),
            );
            attach_problems(&mut o, &entries);
            o
        }
        Err(e) => ToolOutput::error(e),
    }
}

fn cancel_plan(h: &Harness, id: &str) -> ToolOutput {
    let dir = crate::plan::record::plans_dir(h.registry());
    let rec = match crate::plan::record::load(&dir, id) {
        Ok(r) => r,
        Err(e) => return ToolOutput::error(e),
    };
    if rec.status.is_final() {
        return ToolOutput::ok(
            format!("plan {id} had already finished ({})", rec.status.as_str()),
            json!({"plan_id": id, "outcome": "already_finished", "status": rec.status.as_str()}),
        );
    }
    if let Err(e) = crate::plan::record::request_cancel(&dir, id) {
        return ToolOutput::error(format!("cannot request the cancellation: {e}"));
    }
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut now = rec;
    while std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if let Ok(r) = crate::plan::record::load(&dir, id) {
            now = r;
            if now.status.is_final() {
                break;
            }
        }
    }
    let outcome = if now.status.is_final() {
        "cancelled"
    } else {
        "requested"
    };
    ToolOutput::ok(
        format!("plan {id}: {outcome} ({})", now.status.as_str()),
        json!({"plan_id": id, "outcome": outcome, "status": now.status.as_str()}),
    )
}

fn list_plans(h: &Harness) -> ToolOutput {
    let plans = crate::plan::record::list(&crate::plan::record::plans_dir(h.registry()));
    let values: Vec<Value> = plans.iter().map(|p| p.summary_value()).collect();
    let text = if plans.is_empty() {
        "no plans; create one with run_plan".to_string()
    } else {
        let mut s = String::from("plans (newest first):\n");
        for p in &plans {
            let done = p
                .tasks
                .iter()
                .filter(|t| t.state == crate::plan::record::TaskState::Done)
                .count();
            s.push_str(&format!(
                "- {} [{}]: {} ({}/{} tasks) · {}\n",
                p.id,
                p.status.as_str(),
                p.name,
                done,
                p.tasks.len(),
                p.project.display()
            ));
        }
        s
    };
    ToolOutput::ok(text, json!({"plans": values}))
}

// ---------------------------------------------------------------------------
// Problem reports
// ---------------------------------------------------------------------------

/// `report_problem`: the calling agent records a problem with its own task or environment.
fn report_problem(h: &Harness, args: &Value) -> ToolOutput {
    let text = args.get("text").and_then(Value::as_str).unwrap_or_default();
    let run_id = args
        .get("run_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match crate::problems::capture_caller(h.data_dir(), text, run_id) {
        Some(entry) => ToolOutput::ok(
            format!("problem recorded ({}).", entry.at),
            json!({"problem": entry}),
        ),
        None => ToolOutput::error(
            "invalid arguments for report_problem: `text` is empty after trimming",
        ),
    }
}

/// `list_problems`: recent reports, newest first.
fn list_problems(h: &Harness, args: &Value) -> ToolOutput {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(crate::problems::DEFAULT_LIST);
    let entries = crate::problems::recent(h.data_dir(), limit);
    let text = if entries.is_empty() {
        "no problem reports".to_string()
    } else {
        crate::problems::to_text(&entries)
    };
    ToolOutput::ok(text, json!({"problems": entries}))
}
