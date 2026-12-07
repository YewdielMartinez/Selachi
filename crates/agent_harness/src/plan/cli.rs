//! `selachi-agent plan ...`: validate, run, start, inspect, cancel and apply plans.
//!
//! ```text
//! selachi-agent plan validate <file> [--cwd DIR] [--json]
//! selachi-agent plan run      <file> [--cwd DIR] [--start] [--async] [--json]
//! selachi-agent plan start    <id> [--json]
//! selachi-agent plan status   <id> [--json]
//! selachi-agent plan list     [--json]
//! selachi-agent plan cancel   <id> [--json]
//! selachi-agent plan apply    <id> [--dry-run] [--yes] [--json]
//! ```
//!
//! `run` creates the record; with `start = "manual"` (the default) it stays in `draft` until `plan
//! start <id>` (or `run --start`). `--async` starts the plan in a detached child process and returns
//! the id at once. `apply` never applies silently: it shows the plan and asks, like `apply` does for
//! a single run.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::json;

use crate::apply::{ApplyPlan, Confirmation, Risk};
use crate::output::diff_stat_of;
use crate::run::Harness;

use super::engine::{self, ProcessRunner};
use super::record::{self, PlanRecord, PlanStatus, TaskState};
use super::{project_of_plan_file, Plan, PlanFile, ProfileView};

/// A parsed `plan` command.
#[derive(Debug, Clone, PartialEq)]
pub enum PlanCmd {
    Validate {
        file: PathBuf,
        cwd: Option<PathBuf>,
        json: bool,
    },
    Run {
        file: PathBuf,
        cwd: Option<PathBuf>,
        start: bool,
        background: bool,
        json: bool,
    },
    Start {
        id: String,
        json: bool,
    },
    Status {
        id: String,
        json: bool,
    },
    List {
        json: bool,
    },
    Cancel {
        id: String,
        json: bool,
    },
    Apply {
        id: String,
        dry_run: bool,
        yes: bool,
        json: bool,
    },
}

fn allowed_flags(action: &str) -> &'static [&'static str] {
    match action {
        "validate" => &["--cwd", "--json"],
        "run" => &["--cwd", "--start", "--async", "--json"],
        "start" | "status" | "cancel" => &["--json"],
        "list" => &["--json"],
        "apply" => &["--dry-run", "--yes", "--json"],
        _ => &[],
    }
}

/// Parse the arguments after `plan`. `flags` are already split by the main parser.
pub fn parse(
    positional: Vec<String>,
    flags: &[(String, Option<String>)],
) -> Result<PlanCmd, String> {
    let Some(action) = positional.first().cloned() else {
        return Err(
            "`plan` needs an action: validate, run, start, status, list, cancel or apply".into(),
        );
    };
    let allowed = allowed_flags(&action);
    if let Some((bad, _)) = flags.iter().find(|(f, _)| !allowed.contains(&f.as_str())) {
        return Err(format!("`plan {action}` does not take {bad}"));
    }
    let has = |n: &str| flags.iter().any(|(f, _)| f == n);
    let val = |n: &str| {
        flags
            .iter()
            .rev()
            .find(|(f, _)| f == n)
            .and_then(|(_, v)| v.clone())
    };
    let args = &positional[1..];
    let one = |what: &str| -> Result<String, String> {
        match args {
            [x] => Ok(x.clone()),
            [] => Err(format!("`plan {action}` needs {what}")),
            _ => Err(format!("`plan {action}` takes a single {what}")),
        }
    };
    let no_args = || -> Result<(), String> {
        if args.is_empty() {
            Ok(())
        } else {
            Err(format!("`plan {action}` takes no arguments"))
        }
    };
    Ok(match action.as_str() {
        "validate" => PlanCmd::Validate {
            file: PathBuf::from(one("a plan file")?),
            cwd: val("--cwd").map(PathBuf::from),
            json: has("--json"),
        },
        "run" => PlanCmd::Run {
            file: PathBuf::from(one("a plan file")?),
            cwd: val("--cwd").map(PathBuf::from),
            start: has("--start"),
            background: has("--async"),
            json: has("--json"),
        },
        "start" => PlanCmd::Start {
            id: one("a plan id")?,
            json: has("--json"),
        },
        "status" => PlanCmd::Status {
            id: one("a plan id")?,
            json: has("--json"),
        },
        "list" => {
            no_args()?;
            PlanCmd::List {
                json: has("--json"),
            }
        }
        "cancel" => PlanCmd::Cancel {
            id: one("a plan id")?,
            json: has("--json"),
        },
        "apply" => PlanCmd::Apply {
            id: one("a plan id")?,
            dry_run: has("--dry-run"),
            yes: has("--yes"),
            json: has("--json"),
        },
        other => {
            return Err(format!(
                "unknown `plan {other}`; use validate, run, start, status, list, cancel or apply"
            ))
        }
    })
}

fn harness() -> Result<Harness, String> {
    // The coordinator runs its tasks as `selachi-agent run` child processes; exporting the caller's
    // limits here keeps each child from being more restricted than the session that asked for the plan.
    crate::fake::apply_env(Harness::builder().export_child_env(true))?.build()
}

/// Profile info as the engine/record see it.
fn profile_of<'a>(h: &'a Harness, project: &'a Path) -> impl Fn(&str) -> Option<ProfileView> + 'a {
    move |name: &str| {
        let p = h.library(Some(project)).find(name).ok()?;
        Some(ProfileView {
            agent: p.agent,
            model: p.model,
            permission: p.permission.unwrap_or(crate::policy::Permission::ReadOnly),
            worktree: p.worktree,
            write_scope: p.write_scope,
            checks: p.checks,
            memory: p.memory,
        })
    }
}

fn parse_and_validate(
    h: &Harness,
    file: &Path,
    project: &Path,
) -> Result<(PlanFile, Plan), String> {
    let file_plan = PlanFile::parse_file(file).map_err(|e| e.to_string())?;
    let profile = |name: &str| h.library(Some(project)).find(name).is_ok();
    let plan = file_plan
        .validate(file, &profile)
        .map_err(|e| e.to_string())?;
    Ok((file_plan, plan))
}

fn plan_text(plan: &Plan, file: &Path, project: &Path) -> String {
    use std::fmt::Write as _;
    let mut s = format!(
        "plan {:?}: {} · start {}\nproject: {}\nfile: {}\n{} task(s), max_retries {}\n",
        plan.name,
        plan.goal,
        if plan.auto_start { "auto" } else { "manual" },
        project.display(),
        file.display(),
        plan.tasks.len(),
        plan.max_retries
    );
    for &i in &plan.order {
        let t = &plan.tasks[i];
        let _ = writeln!(
            s,
            "  {}{}{} · {}",
            t.id,
            if t.depends.is_empty() {
                String::new()
            } else {
                format!(" (después de {})", t.depends.join(", "))
            },
            if t.scope.is_empty() {
                String::new()
            } else {
                format!(" · escribe en {}", t.scope.join(", "))
            },
            t.profile
        );
    }
    s
}

/// Run `plan start` in a detached child process. Returns its pid.
pub(crate) fn spawn_start(id: &str) -> Result<u32, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot locate the selachi-agent executable: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.args(["plan", "start", id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP: it outlives this process.
        cmd.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    cmd.spawn()
        .map(|c| c.id())
        .map_err(|e| format!("cannot start the plan in the background: {e}"))
}

fn save_json<T: serde::Serialize>(v: &T) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(v).map_err(|e| e.to_string())?
    );
    Ok(())
}

/// Dispatch a parsed command.
pub fn execute(cmd: PlanCmd) -> Result<i32, String> {
    match cmd {
        PlanCmd::Validate { file, cwd, json } => {
            let h = harness()?;
            let project = project_of_plan_file(&file, cwd.as_deref());
            let (file_plan, plan) = parse_and_validate(&h, &file, &project)?;
            if json {
                save_json(&json!({
                    "ok": true,
                    "name": plan.name,
                    "goal": plan.goal,
                    "project": project,
                    "tasks": plan.tasks.iter().map(|t| json!({
                        "id": t.id, "profile": t.profile, "depends": t.depends,
                    })).collect::<Vec<_>>(),
                    "order": plan.order.iter().map(|&i| plan.tasks[i].id.clone()).collect::<Vec<_>>(),
                }))?;
            } else {
                let _ = file_plan;
                print!("{}", plan_text(&plan, &file, &project));
            }
            Ok(0)
        }
        PlanCmd::Run {
            file,
            cwd,
            start,
            background,
            json,
        } => {
            let h = harness()?;
            let project = project_of_plan_file(&file, cwd.as_deref());
            let (file_plan, plan) = parse_and_validate(&h, &file, &project)?;
            let dir = record::plans_dir(h.registry());
            let id = record::new_id(&dir);
            let rec = PlanRecord::from_plan(
                &plan,
                &project,
                id.clone(),
                Some(file),
                &profile_of(&h, &project),
            );
            record::save(&dir, &rec).map_err(|e| format!("cannot write the plan record: {e}"))?;
            record::save_spec(&dir, &id, &file_plan)
                .map_err(|e| format!("cannot write the plan definition: {e}"))?;
            if !start && !plan.auto_start {
                if json {
                    save_json(&rec)?;
                } else {
                    print!("{}", rec.to_text());
                    println!(
                        "draft: run `selachi-agent plan start {id}` (or `plan run --start`) to execute it"
                    );
                }
                return Ok(0);
            }
            if background {
                let pid = spawn_start(&id)?;
                if json {
                    save_json(&json!({"id": id, "status": "running", "async": true, "pid": pid}))?;
                } else {
                    println!(
                        "plan {id} started in the background (pid {pid}); see `selachi-agent plan status {id}`"
                    );
                }
                return Ok(0);
            }
            let runner = ProcessRunner::new(&h);
            let rec = engine::run_plan(&runner, &plan, rec);
            print_record(&rec, json)?;
            Ok(rec.status.exit_code())
        }
        PlanCmd::Start { id, json } => {
            let h = harness()?;
            let dir = record::plans_dir(h.registry());
            let rec = record::load(&dir, &id)?;
            if rec.status != PlanStatus::Draft {
                return Err(format!(
                    "plan {id} is {}, not a draft; only a draft can be started",
                    rec.status.as_str()
                ));
            }
            let file_plan = record::load_spec(&dir, &id)?;
            let profile = |name: &str| h.library(Some(&rec.project)).find(name).is_ok();
            let plan = file_plan
                .validate(Path::new(&format!("{id}.spec.json")), &profile)
                .map_err(|e| e.to_string())?;
            let rec = if rec.tasks.len() == plan.tasks.len() {
                rec
            } else {
                let mut fresh = PlanRecord::from_plan(
                    &plan,
                    &rec.project,
                    id,
                    None,
                    &profile_of(&h, &rec.project),
                );
                fresh.created_at = rec.created_at;
                fresh.source = rec.source;
                fresh
            };
            let runner = ProcessRunner::new(&h);
            let rec = engine::run_plan(&runner, &plan, rec);
            print_record(&rec, json)?;
            Ok(rec.status.exit_code())
        }
        PlanCmd::Status { id, json } => {
            let h = harness()?;
            let rec = record::load(&record::plans_dir(h.registry()), &id)?;
            print_record(&rec, json)?;
            Ok(rec.status.exit_code())
        }
        PlanCmd::List { json } => {
            let h = harness()?;
            let plans = record::list(&record::plans_dir(h.registry()));
            if json {
                let v: Vec<_> = plans.iter().map(|p| p.summary_value()).collect();
                save_json(&json!({"plans": v}))?;
            } else if plans.is_empty() {
                println!("no plans (create one with `selachi-agent plan run <file>`)");
            } else {
                for p in &plans {
                    let done = p
                        .tasks
                        .iter()
                        .filter(|t| t.state == TaskState::Done)
                        .count();
                    println!(
                        "{}  {}  {}  ({}/{})  {}",
                        p.id,
                        p.status.as_str(),
                        p.name,
                        done,
                        p.tasks.len(),
                        p.project.display()
                    );
                }
            }
            Ok(0)
        }
        PlanCmd::Cancel { id, json } => {
            let h = harness()?;
            let dir = record::plans_dir(h.registry());
            let rec = record::load(&dir, &id)?;
            if rec.status.is_final() {
                if json {
                    save_json(
                        &json!({"id": id, "outcome": "already_finished", "status": rec.status.as_str()}),
                    )?;
                } else {
                    println!("plan {id} had already finished ({})", rec.status.as_str());
                }
                return Ok(0);
            }
            record::request_cancel(&dir, &id)
                .map_err(|e| format!("cannot request the cancellation: {e}"))?;
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            let mut now = rec;
            while std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if let Ok(r) = record::load(&dir, &id) {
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
            if json {
                save_json(&json!({"id": id, "outcome": outcome, "status": now.status.as_str()}))?;
            } else {
                println!("plan {id}: {outcome} ({})", now.status.as_str());
            }
            Ok(0)
        }
        PlanCmd::Apply {
            id,
            dry_run,
            yes,
            json,
        } => {
            let h = harness()?;
            apply_command(&h, &id, dry_run, yes, json)
        }
    }
}

fn print_record(rec: &PlanRecord, json: bool) -> Result<(), String> {
    if json {
        save_json(rec)
    } else {
        print!("{}", rec.to_text());
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// plan apply (same confirmation rules as `selachi-agent apply`)
// ---------------------------------------------------------------------------

fn change_name(k: &git_svc::DeltaKind) -> &'static str {
    match k {
        git_svc::DeltaKind::Added => "added",
        git_svc::DeltaKind::Deleted => "deleted",
        git_svc::DeltaKind::TypeChanged => "type_changed",
        _ => "modified",
    }
}

fn sensitive_reason(path: &str) -> Option<String> {
    let p = path.replace('\\', "/");
    let lower = p.to_ascii_lowercase();
    if p.split('/').any(|c| c == "..") || p.starts_with('/') || p.chars().nth(1) == Some(':') {
        return Some(format!("{path} points outside the project"));
    }
    if lower == ".git" || lower.starts_with(".git/") || lower.contains("/.git/") {
        return Some(format!("{path} is inside .git"));
    }
    if lower.starts_with(".github/workflows/") {
        return Some(format!(
            "{path} is a CI workflow (it runs with your repository's secrets)"
        ));
    }
    None
}

fn git(target: &Path, args: &[&str], stdin: Option<&[u8]>) -> std::io::Result<(bool, String)> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(target)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    agents_driver::proc::hide_window(&mut cmd);
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let _ = pipe.write_all(data);
    }
    let out = child.wait_with_output()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok((out.status.success(), text.trim().to_string()))
}

/// What `plan apply` would do (read-only): the record and the same [`ApplyPlan`] `apply` shows.
pub fn plan_apply(h: &Harness, id: &str) -> Result<(PlanRecord, ApplyPlan), String> {
    let dir = record::plans_dir(h.registry());
    let rec = record::load(&dir, id)?;
    if !rec.status.is_final() {
        return Err(format!(
            "plan {id} is still {}; apply it when it has finished",
            rec.status.as_str()
        ));
    }
    let Some(worktree) = rec.worktree.clone() else {
        return Err(format!("plan {id} never started, so it changed nothing"));
    };
    if !worktree.is_dir() {
        return Err(format!(
            "the plan worktree {} no longer exists",
            worktree.display()
        ));
    }
    let Some(base) = rec.base_checkpoint.clone() else {
        return Err(format!(
            "plan {id} has no base checkpoint, so its changes cannot be extracted"
        ));
    };
    let source = git_svc::Repo::discover(&worktree)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{} is not a git repository any more", worktree.display()))?;
    let target = git_svc::Repo::discover(&rec.project)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{} is not a git repository any more", rec.project.display()))?;
    let changes = source
        .changed_files_since(&base)
        .map_err(|e| e.to_string())?;
    let patch = source
        .diff_since_checkpoint(&base)
        .map_err(|e| e.to_string())?;
    let files: Vec<crate::apply::PlanFile> = changes
        .iter()
        .map(|c| crate::apply::PlanFile {
            path: c.path.to_string_lossy().replace('\\', "/"),
            change: change_name(&c.kind),
        })
        .collect();
    let mut risk_reasons: Vec<String> = Vec::new();
    risk_reasons.extend(files.iter().filter_map(|f| sensitive_reason(&f.path)));
    let risk = if risk_reasons.is_empty() {
        Risk::Normal
    } else {
        Risk::Full
    };
    let (applies_cleanly, conflict) = if patch.trim().is_empty() {
        (true, None)
    } else {
        match git(
            &target.root,
            &["apply", "--check", "--whitespace=nowarn", "-"],
            Some(patch.as_bytes()),
        ) {
            Ok((true, _)) => (true, None),
            Ok((false, msg)) => (false, Some(msg)),
            Err(e) => (false, Some(format!("cannot run git: {e}"))),
        }
    };
    let overlaps_uncommitted = match target.status() {
        Ok(st) => {
            let mut dirty: Vec<String> = st
                .staged
                .iter()
                .chain(st.unstaged.iter())
                .map(|c| c.path.to_string_lossy().replace('\\', "/"))
                .chain(
                    st.untracked
                        .iter()
                        .map(|p| p.to_string_lossy().replace('\\', "/")),
                )
                .collect();
            dirty.sort();
            dirty.dedup();
            files
                .iter()
                .filter(|f| dirty.contains(&f.path))
                .map(|f| f.path.clone())
                .collect()
        }
        Err(_) => Vec::new(),
    };
    let already_applied = rec.applied_at.is_some();
    let empty = files.is_empty() || patch.trim().is_empty();
    let plan = ApplyPlan {
        run_id: rec.id.clone(),
        source: store::paths::clean_display(&worktree.to_string_lossy()),
        target: store::paths::clean_display(&target.root.to_string_lossy()),
        files,
        diff_stat: diff_stat_of(&patch),
        risk,
        risk_reasons,
        applies_cleanly,
        conflict,
        overlaps_uncommitted,
        already_applied,
        empty,
        requires_confirmation: true,
        can_apply: applies_cleanly && !empty && !already_applied,
        dry_run: false,
    };
    Ok((rec, plan))
}

fn apply_command(
    h: &Harness,
    id: &str,
    dry_run: bool,
    yes: bool,
    json: bool,
) -> Result<i32, String> {
    let (rec, mut plan) = plan_apply(h, id)?;
    if dry_run {
        plan.dry_run = true;
        if json {
            save_json(&plan)?;
        } else {
            print!("{}", plan.to_text());
            println!("(dry run: nothing was changed)");
        }
        return Ok(0);
    }
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let confirmation = if yes {
        if plan.risk == Risk::Full {
            return Err(format!(
                "--yes is not allowed for a full-risk apply ({}); run it on a terminal and confirm there",
                plan.risk_reasons.join("; ")
            ));
        }
        Confirmation::Flag
    } else if tty {
        print!("{}", plan.to_text());
        if !plan.can_apply {
            return Err("this plan cannot be applied (see above)".into());
        }
        let (question, expected) = if plan.risk == Risk::Full {
            (
                "This is a FULL-risk apply. Type `apply` to continue: ",
                "apply",
            )
        } else {
            ("Apply these changes to the project? [y/N] ", "y")
        };
        print!("{question}");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).ok();
        let answer = line.trim();
        if !answer.eq_ignore_ascii_case(expected)
            && !(expected == "y" && answer.eq_ignore_ascii_case("yes"))
        {
            println!("not applied");
            return Ok(1);
        }
        Confirmation::Interactive
    } else {
        return Err(
            "apply needs confirmation: run it on a terminal, pass --yes (normal-risk changes only), or use --dry-run to see the plan"
                .into(),
        );
    };
    apply_confirmed(h, rec, &plan)?;
    let _ = confirmation;
    if json {
        save_json(&json!({
            "id": id,
            "applied": true,
            "files": plan.files.len(),
            "target": plan.target,
            "diff_stat": plan.diff_stat,
        }))?;
    } else {
        println!("applied {} file(s) to {}", plan.files.len(), plan.target);
    }
    Ok(0)
}

/// Applies a plan the user already confirmed (terminal prompt, `--yes` or the app's dialog): the
/// plan worktree's diff since its base checkpoint goes onto the project with `git apply`, and the
/// record is marked applied.
pub fn apply_confirmed(h: &Harness, rec: PlanRecord, plan: &ApplyPlan) -> Result<(), String> {
    let id = rec.id.clone();
    if !plan.can_apply {
        let why = plan.conflict.as_deref().unwrap_or("nothing to apply");
        return Err(format!("this plan cannot be applied: {why}"));
    }
    let patch = git_svc::Repo::discover(
        rec.worktree
            .as_ref()
            .ok_or_else(|| "plan has no worktree".to_string())?,
    )
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "the plan worktree is not a git repository".to_string())?
    .diff_since_checkpoint(
        rec.base_checkpoint
            .as_deref()
            .ok_or_else(|| "plan has no base checkpoint".to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let target = PathBuf::from(&plan.target);
    match git(
        &target,
        &["apply", "--whitespace=nowarn", "-"],
        Some(patch.as_bytes()),
    ) {
        Ok((true, _)) => {}
        Ok((false, msg)) => return Err(format!("git apply failed: {msg}")),
        Err(e) => return Err(format!("cannot run git: {e}")),
    }
    let mut rec = rec;
    rec.applied_at = Some(record::now_rfc3339());
    let dir = record::plans_dir(h.registry());
    if let Err(e) = record::save(&dir, &rec) {
        log::warn!("agent_harness: applied plan {id} but could not record it: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{plans_dir_in, PlanError};

    fn p(args: &[&str]) -> Result<PlanCmd, String> {
        let mut positional = Vec::new();
        let mut flags = Vec::new();
        for a in args {
            if let Some((name, value)) = a.split_once('=') {
                flags.push((name.to_string(), Some(value.to_string())));
            } else if a.starts_with("--") {
                flags.push((a.to_string(), None));
            } else {
                positional.push(a.to_string());
            }
        }
        parse(positional, &flags)
    }

    #[test]
    fn parses_every_action() {
        assert_eq!(
            p(&["validate", "x.toml", "--cwd=C:/p"]).unwrap(),
            PlanCmd::Validate {
                file: PathBuf::from("x.toml"),
                cwd: Some(PathBuf::from("C:/p")),
                json: false
            }
        );
        assert!(matches!(
            p(&["run", "x.toml", "--start", "--async"]).unwrap(),
            PlanCmd::Run {
                start: true,
                background: true,
                ..
            }
        ));
        assert_eq!(
            p(&["start", "plan-1"]).unwrap(),
            PlanCmd::Start {
                id: "plan-1".into(),
                json: false
            }
        );
        assert_eq!(
            p(&["list", "--json"]).unwrap(),
            PlanCmd::List { json: true }
        );
        assert!(matches!(
            p(&["apply", "plan-1", "--dry-run"]).unwrap(),
            PlanCmd::Apply {
                dry_run: true,
                yes: false,
                ..
            }
        ));
    }

    #[test]
    fn rejects_unknown_and_missing_arguments() {
        assert!(p(&["bogus"]).unwrap_err().contains("unknown"));
        assert!(p(&[]).unwrap_err().contains("needs an action"));
        assert!(p(&["run"]).unwrap_err().contains("needs a plan file"));
        assert!(p(&["list", "x"])
            .unwrap_err()
            .contains("takes no arguments"));
        assert!(p(&["status", "a", "b"]).unwrap_err().contains("single"));
        assert!(p(&["status", "x", "--start"])
            .unwrap_err()
            .contains("does not take --start"));
    }

    #[test]
    fn plan_files_are_detected_next_to_the_project() {
        assert_eq!(
            project_of_plan_file(Path::new("C:/repo/.selachi/plans/a.toml"), None),
            PathBuf::from("C:/repo")
        );
        assert_eq!(
            plans_dir_in(Path::new("C:/repo")),
            PathBuf::from("C:/repo/.selachi/plans")
        );
    }

    #[test]
    fn plan_errors_are_displayed_with_their_path() {
        let e = PlanError::one(Path::new("x.toml"), "`goal` is required");
        assert!(e.to_string().contains("x.toml: `goal` is required"));
    }
}
