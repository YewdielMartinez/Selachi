//! `selachi-agent team ...`: list, show, dry-run, run, init, status, result, cancel.
//!
//! ```text
//! selachi-agent team list    [--cwd DIR] [--json]
//! selachi-agent team show    <team> [--cwd DIR] [--json]
//! selachi-agent team dry-run <team> "<task>" [--cwd DIR] [--files a,b] [--all] [--budget-tokens N] [--json]
//! selachi-agent team run     <team> "<task>" [--cwd DIR] [--files a,b] [--all] [--budget-tokens N] [--json]   ("-" = stdin)
//! selachi-agent team init    [--project] [--cwd DIR] [--only NAME[,NAME]] [--force] [--dry-run]
//! selachi-agent team status|result|cancel <team_run_id> [--json]
//! ```
//!
//! `dry-run` prints each role's exact final prompt and effective limits and runs nothing.
//! Exit codes of `run`: 0 every role that had to run did, 1 some failed, 3 refused, 5 cancelled.

use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::cli::{harness, warn_config};
use crate::profiles::cli::{project_root, short, write_all};

use super::engine::{dry_specs, run_team, spec_to_request, ProcessRunner, TeamRequest};
use super::record::TeamStatus;
use super::{slugify, templates, TeamLibrary};

/// Marker `run --announce-team-id` prints on stderr as soon as the team run exists.
pub const TEAM_ID_MARKER: &str = "SELACHI_TEAM_ID=";

/// A parsed `team` command.
#[derive(Debug, Clone, PartialEq)]
pub enum TeamCmd {
    List {
        json: bool,
        cwd: Option<PathBuf>,
    },
    Show {
        name: String,
        json: bool,
        cwd: Option<PathBuf>,
    },
    DryRun {
        run: TeamRunArgs,
        json: bool,
    },
    Run {
        run: TeamRunArgs,
        json: bool,
        announce: bool,
    },
    Init {
        project: bool,
        force: bool,
        dry_run: bool,
        cwd: Option<PathBuf>,
        only: Vec<String>,
    },
    Status {
        id: String,
        json: bool,
    },
    Result {
        id: String,
        json: bool,
    },
    Cancel {
        id: String,
        json: bool,
    },
}

/// What `run` and `dry-run` take.
#[derive(Debug, Clone, PartialEq)]
pub struct TeamRunArgs {
    pub team: String,
    /// `-` = stdin.
    pub task: String,
    pub cwd: Option<PathBuf>,
    pub files: Option<Vec<String>>,
    pub all: bool,
    pub budget_tokens: Option<u64>,
}

type Flags = [(String, Option<String>)];

fn allowed(action: &str) -> &'static [&'static str] {
    match action {
        "list" | "show" => &["--cwd", "--json"],
        "dry-run" => &["--cwd", "--json", "--files", "--all", "--budget-tokens"],
        "run" => &[
            "--cwd",
            "--json",
            "--files",
            "--all",
            "--budget-tokens",
            "--announce-team-id",
        ],
        "init" => &["--project", "--cwd", "--only", "--force", "--dry-run"],
        "status" | "result" | "cancel" => &["--json"],
        _ => &[],
    }
}

/// Parse what follows `team`.
pub fn parse(mut positional: Vec<String>, flags: &Flags) -> Result<TeamCmd, String> {
    if positional.is_empty() {
        return Err("`team` needs an action: list, show <team>, dry-run <team> \"<task>\", run <team> \"<task>\", init, status|result|cancel <id>".into());
    }
    let action = positional.remove(0);
    let ok = allowed(&action);
    if ok.is_empty() {
        return Err(format!(
            "unknown team action `{action}` (list, show, dry-run, run, init, status, result, cancel)"
        ));
    }
    if let Some((bad, _)) = flags.iter().find(|(f, _)| !ok.contains(&f.as_str())) {
        return Err(format!("`team {action}` does not take {bad}"));
    }
    let has = |n: &str| flags.iter().any(|(f, _)| f == n);
    let val = |n: &str| {
        flags
            .iter()
            .rev()
            .find(|(f, _)| f == n)
            .and_then(|(_, v)| v.clone())
    };
    let cwd = val("--cwd").map(PathBuf::from);
    let json = has("--json");
    let run_args = |mut positional: Vec<String>| -> Result<TeamRunArgs, String> {
        if positional.len() < 2 {
            return Err(format!(
                "`team {action}` needs a team and a task: {action} <team> \"<task>\" (quote names with spaces)"
            ));
        }
        let team = positional.remove(0);
        Ok(TeamRunArgs {
            team,
            task: positional.join(" "),
            cwd: cwd.clone(),
            files: val("--files").map(|v| {
                v.split(',')
                    .map(|s| s.trim().replace('\\', "/"))
                    .filter(|s| !s.is_empty())
                    .collect()
            }),
            all: has("--all"),
            budget_tokens: val("--budget-tokens")
                .map(|v| {
                    v.replace('_', "")
                        .parse::<u64>()
                        .map_err(|_| format!("--budget-tokens `{v}` is not a number"))
                })
                .transpose()?,
        })
    };
    let one = |positional: &[String], what: &str| -> Result<String, String> {
        match positional {
            [x] => Ok(x.clone()),
            [] => Err(format!("`team {action}` needs {what}")),
            _ => Err(format!(
                "`team {action}` takes a single {what} (quote names with spaces)"
            )),
        }
    };
    Ok(match action.as_str() {
        "list" => {
            if !positional.is_empty() {
                return Err("`team list` takes no arguments".into());
            }
            TeamCmd::List { json, cwd }
        }
        "show" => TeamCmd::Show {
            name: one(&positional, "a team name")?,
            json,
            cwd,
        },
        "dry-run" => TeamCmd::DryRun {
            run: run_args(positional)?,
            json,
        },
        "run" => TeamCmd::Run {
            run: run_args(positional)?,
            json,
            announce: has("--announce-team-id"),
        },
        "init" => {
            if !positional.is_empty() {
                return Err(
                    "`team init` takes no arguments (use --only NAME to pick starters)".into(),
                );
            }
            TeamCmd::Init {
                project: has("--project"),
                force: has("--force"),
                dry_run: has("--dry-run"),
                cwd,
                only: val("--only")
                    .map(|v| {
                        v.split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        }
        "status" => TeamCmd::Status {
            id: one(&positional, "a team run id")?,
            json,
        },
        "result" => TeamCmd::Result {
            id: one(&positional, "a team run id")?,
            json,
        },
        "cancel" => TeamCmd::Cancel {
            id: one(&positional, "a team run id")?,
            json,
        },
        _ => unreachable!("filtered above"),
    })
}

fn library(h: &crate::run::Harness, root: Option<&std::path::Path>) -> TeamLibrary {
    let (settings, _) = crate::profiles::load_settings(h.data_dir());
    TeamLibrary::new(h.data_dir(), root, settings.project_profiles)
}

/// The library of the data dir and project the CLI would use (what `team list` reads).
pub fn library_for(h: &crate::run::Harness, root: Option<&std::path::Path>) -> TeamLibrary {
    library(h, root)
}

fn print_json(v: &Value) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(v).map_err(|e| e.to_string())?
    );
    Ok(())
}

fn read_task(task: &str) -> Result<String, String> {
    if task.trim() == "-" {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| format!("cannot read the task from stdin: {e}"))?;
        Ok(s)
    } else {
        Ok(task.to_string())
    }
}

fn request_of(
    run: &TeamRunArgs,
    task: String,
    h: &crate::run::Harness,
) -> Result<TeamRequest, String> {
    let cwd = match &run.cwd {
        Some(_) => project_root(&run.cwd)?,
        None => project_root(&None)?,
    };
    let caller = h.caller();
    Ok(TeamRequest {
        task,
        cwd,
        files: run.files.clone(),
        ignore_when: run.all,
        launcher: caller.channel.clone(),
        parent_thread_id: caller.parent_thread,
        parent_tab: caller.parent_tab.clone(),
        budget_tokens: run.budget_tokens,
    })
}

/// Text of `team list`.
pub fn list_text(l: &super::Listing, lib: &TeamLibrary) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    if l.teams.is_empty() {
        let _ = writeln!(s, "no teams found.");
        let _ = writeln!(s, "  global:  {}", lib.global_dir.display());
        if let Some(p) = &lib.project_dir {
            let _ = writeln!(s, "  project: {}", p.display());
        }
        let _ = writeln!(
            s,
            "`selachi-agent team init` writes starter roles and teams."
        );
    } else {
        let w = l
            .teams
            .iter()
            .map(|t| t.name.chars().count())
            .max()
            .unwrap_or(4)
            .clamp(4, 28);
        let _ = writeln!(
            s,
            "{:<w$}  {:<10} {:<5} {:<8} DESCRIPTION",
            "TEAM", "MODE", "ROLES", "SCOPE"
        );
        for t in &l.teams {
            let _ = writeln!(
                s,
                "{:<w$}  {:<10} {:<5} {:<8} {}",
                short(&t.name, w),
                t.mode.as_str(),
                t.roles.len(),
                if t.shadows_global {
                    "project*"
                } else {
                    t.scope.as_str()
                },
                short(&t.description, 60)
            );
        }
    }
    if !l.roles.is_empty() {
        let _ = writeln!(
            s,
            "\nroles: {}",
            l.roles
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    for e in &l.errors {
        let _ = writeln!(s, "error: {e}");
    }
    s
}

fn show_text(t: &super::ResolvedTeam) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    let _ = writeln!(
        s,
        "{}  ({}: {})\n{}",
        t.team.name,
        t.team.scope.as_str(),
        store::paths::clean_display(&t.team.path.to_string_lossy()),
        t.team.description
    );
    let _ = writeln!(
        s,
        "mode: {}   max_concurrent: {}   budget_tokens: {}   executor: {}   synthesizer: {}",
        t.team.mode.as_str(),
        t.team.max_concurrent,
        t.team
            .budget_tokens
            .map(|b| b.to_string())
            .unwrap_or_else(|| "-".into()),
        t.team.executor.as_deref().unwrap_or("-"),
        t.team.synthesizer.as_deref().unwrap_or("-")
    );
    for r in t.roles.iter().chain(t.synthesizer.iter()) {
        let _ = writeln!(
            s,
            "\n- {} [{}] agent: {}  profile: {}  permission: {}  when: {}\n  {}",
            r.label,
            r.name,
            r.agent.as_deref().unwrap_or("(profile's)"),
            r.profile.as_deref().unwrap_or("-"),
            r.permission
                .map(|p| p.as_str())
                .unwrap_or("(profile's / read-only)"),
            if r.when.is_empty() {
                "always".to_string()
            } else {
                r.when.join(", ")
            },
            short(&r.focus, 200)
        );
    }
    s
}

/// Run a `team` command; returns the exit code.
pub fn execute(cmd: TeamCmd) -> Result<i32, String> {
    match cmd {
        TeamCmd::List { json, cwd } => {
            let h = harness(false)?;
            warn_config(&h);
            let root = project_root(&cwd)?;
            let lib = library(&h, Some(&root));
            let l = lib.list();
            if json {
                print_json(&list_value(&l, &lib))?;
            } else {
                print!("{}", list_text(&l, &lib));
            }
            Ok(0)
        }
        TeamCmd::Show { name, json, cwd } => {
            let h = harness(false)?;
            warn_config(&h);
            let root = project_root(&cwd)?;
            let t = library(&h, Some(&root)).find(&name)?;
            if json {
                print_json(&resolved_value(&t))?;
            } else {
                print!("{}", show_text(&t));
            }
            Ok(0)
        }
        TeamCmd::DryRun { run, json } => {
            let h = harness(false)?;
            warn_config(&h);
            let task = read_task(&run.task)?;
            let req = request_of(&run, task, &h)?;
            let team = library(&h, Some(&req.cwd)).find(&run.team)?;
            let runner = ProcessRunner::new(&h);
            let specs = dry_specs(&runner, &team, &req);
            let mut out = Vec::new();
            let mut text = String::new();
            for (entry, spec) in &specs {
                let prepared = h.prepare(&spec_to_request(spec));
                match prepared {
                    Ok(p) => {
                        out.push(json!({"role": entry.role, "label": entry.label, "phase": entry.phase.as_str(), "prepared": p.to_value()}));
                        text.push_str(&format!(
                            "=== {} [{}] ===\n{}\n",
                            entry.label,
                            entry.phase.as_str(),
                            p.to_text()
                        ));
                    }
                    Err(r) => {
                        out.push(json!({"role": entry.role, "label": entry.label, "phase": entry.phase.as_str(), "refused": true, "code": r.code, "reason": r.reason}));
                        text.push_str(&format!(
                            "=== {} [{}] ===\nrefused: {}\n\n",
                            entry.label,
                            entry.phase.as_str(),
                            r.reason
                        ));
                    }
                }
            }
            if json {
                print_json(
                    &json!({"dry_run": true, "team": team.team.name, "mode": team.team.mode.as_str(), "roles": out}),
                )?;
            } else {
                print!("{text}");
                println!("(dry run: nothing was run)");
            }
            Ok(0)
        }
        TeamCmd::Run {
            run,
            json,
            announce,
        } => {
            let h = harness(false)?;
            warn_config(&h);
            let task = read_task(&run.task)?;
            if task.trim().is_empty() {
                return Err("the task is empty".into());
            }
            let req = request_of(&run, task, &h)?;
            if !h.config().enabled {
                eprintln!("selachi-agent: refused: delegation is turned off ([delegation] enabled = false in config.toml)");
                return Ok(3);
            }
            let team = library(&h, Some(&req.cwd)).find(&run.team)?;
            let runner = ProcessRunner::new(&h);
            let rec = run_team(&runner, &team, &req, &|id| {
                if announce {
                    use std::io::Write as _;
                    let mut e = std::io::stderr();
                    let _ = writeln!(e, "{TEAM_ID_MARKER}{id}");
                    let _ = e.flush();
                }
            });
            let mut out = std::io::stdout();
            use std::io::Write as _;
            let _ = if json {
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&rec).unwrap_or_default()
                )
            } else {
                write!(out, "{}", rec.to_text())
            };
            let _ = out.flush();
            Ok(rec.status.exit_code())
        }
        TeamCmd::Init {
            project,
            force,
            dry_run,
            cwd,
            only,
        } => {
            let h = harness(false)?;
            let dir = if project {
                store::paths::project_teams_dir(&project_root(&cwd)?)
            } else {
                store::paths::teams_dir_in(h.data_dir())
            };
            let mut roles = templates::starter_roles();
            let mut teams = templates::starter_teams();
            if !only.is_empty() {
                let want: Vec<String> = only.iter().map(|o| o.to_lowercase()).collect();
                let is = |n: &str, w: &String| n.to_lowercase() == *w || slugify(n) == *w;
                if let Some(bad) = want.iter().find(|w| {
                    !roles.iter().any(|r| is(&r.name, w)) && !teams.iter().any(|t| is(&t.name, w))
                }) {
                    return Err(format!(
                        "no starter role or team named `{bad}` (roles: {}; teams: {})",
                        roles
                            .iter()
                            .map(|r| r.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                        teams
                            .iter()
                            .map(|t| t.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                roles.retain(|r| want.iter().any(|w| is(&r.name, w)));
                teams.retain(|t| want.iter().any(|w| is(&t.name, w)));
            }
            let mut items: Vec<(PathBuf, String)> = Vec::new();
            for r in &roles {
                let (file, text) = templates::render_role(r);
                items.push((super::roles_dir(&dir).join(file), text));
            }
            for t in &teams {
                let (file, text) = templates::render_team(t);
                items.push((dir.join(file), text));
            }
            if dry_run {
                for (path, text) in &items {
                    println!("--- {} ---\n{text}", path.display());
                }
                println!("(dry run: nothing was written)");
                return Ok(0);
            }
            // two folders: check every file before writing any
            let existing: Vec<String> = items
                .iter()
                .filter(|(p, _)| p.exists())
                .map(|(p, _)| p.display().to_string())
                .collect();
            if !existing.is_empty() && !force {
                return Err(format!(
                    "refusing to overwrite {} (use --force to replace {})",
                    existing.join(", "),
                    if existing.len() == 1 { "it" } else { "them" }
                ));
            }
            for (path, text) in &items {
                let parent = path.parent().unwrap_or(&dir).to_path_buf();
                write_all(&parent, &[(path.clone(), text.clone())], true)?;
                println!("wrote {}", path.display());
            }
            Ok(0)
        }
        TeamCmd::Status { id, json } | TeamCmd::Result { id, json } => {
            let h = harness(false)?;
            let rec = h.registry().load_team(&id)?;
            if json {
                print_json(&serde_json::to_value(&rec).map_err(|e| e.to_string())?)?;
            } else {
                print!("{}", rec.to_text());
            }
            Ok(0)
        }
        TeamCmd::Cancel { id, json } => {
            let h = harness(false)?;
            let rec = h.registry().load_team(&id)?;
            if rec.status.is_final() {
                if json {
                    print_json(
                        &json!({"team_run_id": id, "outcome": "already_finished", "status": rec.status.as_str()}),
                    )?;
                } else {
                    println!(
                        "team run {id} had already finished ({})",
                        rec.status.as_str()
                    );
                }
                return Ok(0);
            }
            h.registry()
                .request_team_cancel(&id)
                .map_err(|e| format!("cannot request the cancellation: {e}"))?;
            let end = Instant::now() + Duration::from_secs(30);
            let mut now = rec;
            while Instant::now() < end {
                std::thread::sleep(Duration::from_millis(200));
                now = h.registry().load_team(&id)?;
                if now.status.is_final() {
                    break;
                }
            }
            if json {
                print_json(
                    &json!({"team_run_id": id, "outcome": if now.status == TeamStatus::Cancelled { "cancelled" } else { "requested" }, "status": now.status.as_str()}),
                )?;
            } else {
                println!(
                    "team run {id}: {}",
                    if now.status.is_final() {
                        now.status.as_str().to_string()
                    } else {
                        "cancellation requested; the roles are stopping".into()
                    }
                );
            }
            Ok(0)
        }
    }
}

/// JSON of `team list --json` and `list_teams`.
pub fn list_value(l: &super::Listing, lib: &TeamLibrary) -> Value {
    json!({
        "teams": l.teams.iter().map(|t| t.to_value()).collect::<Vec<_>>(),
        "roles": l.roles.iter().map(|r| r.to_value()).collect::<Vec<_>>(),
        "errors": l.errors.iter().map(|e| json!({"path": store::paths::clean_display(&e.path.to_string_lossy()), "problems": e.problems})).collect::<Vec<_>>(),
        "dirs": {
            "global": store::paths::clean_display(&lib.global_dir.to_string_lossy()),
            "project": lib.project_dir.as_ref().map(|d| store::paths::clean_display(&d.to_string_lossy())),
        },
    })
}

/// JSON of one team with its roles.
pub fn resolved_value(t: &super::ResolvedTeam) -> Value {
    let mut v = t.team.to_value();
    v["role_details"] = Value::Array(t.roles.iter().map(|r| r.to_value()).collect());
    v["synthesizer_role"] = t
        .synthesizer
        .as_ref()
        .map(|r| r.to_value())
        .unwrap_or(Value::Null);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(line: &str) -> Result<TeamCmd, String> {
        let mut positional = Vec::new();
        let mut flags: Vec<(String, Option<String>)> = Vec::new();
        let mut it = line.split_whitespace().map(str::to_string);
        while let Some(a) = it.next() {
            if matches!(
                a.as_str(),
                "--files" | "--cwd" | "--budget-tokens" | "--only"
            ) {
                flags.push((a, it.next()));
            } else if a.starts_with("--") {
                flags.push((a, None));
            } else {
                positional.push(a);
            }
        }
        parse(positional, &flags)
    }

    #[test]
    fn team_command_lines() {
        assert!(matches!(
            p("list --json").unwrap(),
            TeamCmd::List { json: true, .. }
        ));
        let TeamCmd::Run { run, announce, .. } = p("run Equipo haz esto --files a.rs,b/c.tsx --all --budget-tokens 1_000 --announce-team-id").unwrap() else { panic!() };
        assert_eq!(
            (run.team.as_str(), run.task.as_str()),
            ("Equipo", "haz esto")
        );
        assert_eq!(run.files.unwrap(), ["a.rs", "b/c.tsx"]);
        assert!(run.all && announce);
        assert_eq!(run.budget_tokens, Some(1000));
        assert!(p("run Equipo")
            .unwrap_err()
            .contains("needs a team and a task"));
        assert!(p("dry-run E t --announce-team-id")
            .unwrap_err()
            .contains("does not take"));
        assert!(p("nope").unwrap_err().contains("unknown team action"));
        assert!(p("").unwrap_err().contains("needs an action"));
        assert!(p("show").unwrap_err().contains("needs a team name"));
        assert!(matches!(p("cancel 5").unwrap(), TeamCmd::Cancel { .. }));
        assert!(matches!(
            p("init --only tester,backend --force").unwrap(),
            TeamCmd::Init { force: true, .. }
        ));
        assert!(p("run E t --budget-tokens x")
            .unwrap_err()
            .contains("not a number"));
    }
}
