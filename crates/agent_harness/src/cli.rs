//! `selachi-agent`: argument parsing and the commands.
//!
//! ```text
//! selachi-agent list   [--json] [--models]
//! selachi-agent run    <agent> [--cwd DIR] [--model M] [--permission read-only|ask|accept-edits]
//!                      [--worktree] [--timeout 15m] [--budget-tokens N] [--approvals ask|allowlist|auto]
//!                      [--json] "<prompt>"   ("-" = stdin)
//! selachi-agent run    --profile <name> [--agent A] [options] "<prompt>"
//! selachi-agent continue <run_id> [--agent A] [--model M] [--prompt "<extra>"] [run options]
//!                      [--cancel-previous] [--json]   (a new run that takes over a finished one)
//! selachi-agent profiles list|show|dry-run|init|import-claude ...   (see [`crate::profiles::cli`])
//! selachi-agent team list|show|dry-run|run|init|status|result|cancel ...   (see [`crate::teams::cli`])
//! selachi-agent plan validate|run|start|status|list|cancel|apply ...   (see [`crate::plan::cli`])
//! selachi-agent stats [--days N] [--json]   (see [`crate::stats`])
//! selachi-agent problems [--limit N] [--run ID] [--json]   (see [`crate::problems`])
//! selachi-agent status <run_id> [--json]
//! selachi-agent result <run_id> [--json]
//! selachi-agent cancel <run_id> [--json]
//! selachi-agent diff   <run_id> [--stat]
//! selachi-agent apply  <run_id> [--dry-run] [--yes] [--json]
//! selachi-agent mcp
//! ```
//!
//! Exit codes: 0 ok, 1 the run failed, 2 usage error, 3 refused by a rule, 4 timed out, 5 cancelled,
//! 6 token budget exceeded.

use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use crate::agents::{list_agents, ModelsMode};
use crate::apply::{Confirmation, Risk};
use crate::approval_policy::ApprovalMode;
use crate::control::CancelOutcome;
use crate::output::RunStatus;
use crate::plan::cli::{self as plan_cli, PlanCmd};
use crate::policy::Permission;
use crate::profiles::cli::{self as profiles_cli, ProfilesCmd};
use crate::run::{ContinueRequest, Harness, RunRequest};
use crate::teams::cli::{self as teams_cli, TeamCmd};

pub const USAGE: &str = "\
selachi-agent: delegate work to another coding agent (Claude Code, Codex, OpenCode, Gemini, Antigravity)

USAGE
  selachi-agent list   [--json] [--models [--refresh]]   (--models: the models and efforts each agent itself reports, cached 24 h; --refresh asks them again)
  selachi-agent run    <agent> [options] \"<prompt>\"        (use - to read the prompt from stdin)
  selachi-agent run    --profile <name> [options] \"<prompt>\"  (agent, model, limits and instructions from a profile)
  selachi-agent continue <run_id> [--agent <a>] [--model <m>] [--prompt \"<extra>\"] [run options] [--cancel-previous]
                            (a new run that takes over a finished one: same limits/permission/cwd unless given)
  selachi-agent profiles list    [--cwd <dir>] [--json]
  selachi-agent profiles show    <name> [--cwd <dir>] [--json]
  selachi-agent profiles dry-run <name> \"<prompt>\" [run options]   (prints the exact final prompt and the effective limits; runs nothing)
  selachi-agent profiles init    [--project] [--only <name>] [--force] [--dry-run]   (writes the starter profiles)
  selachi-agent profiles import-claude [--project] [--from <dir>] [--force] [--dry-run] [--yes]   (Claude Code subagents -> profiles)
  selachi-agent team list    [--cwd <dir>] [--json]
  selachi-agent team show    <team> [--cwd <dir>] [--json]
  selachi-agent team dry-run <team> \"<task>\" [--files a,b] [--all]   (each role's exact prompt and limits; runs nothing)
  selachi-agent team run     <team> \"<task>\" [--files a,b] [--all] [--budget-tokens <n>] [--json]   (the task goes to each role of the team)
  selachi-agent team init    [--project] [--only <name>] [--force] [--dry-run]   (writes starter roles and teams)
  selachi-agent team status|result|cancel <team_run_id> [--json]
  selachi-agent plan validate <file> [--cwd <dir>] [--json]
  selachi-agent plan run      <file> [--cwd <dir>] [--start] [--async] [--json]   (start=manual stays in draft)
  selachi-agent plan start    <id> [--json]
  selachi-agent plan status   <id> [--json]
  selachi-agent plan list     [--json]
  selachi-agent plan cancel   <id> [--json]
  selachi-agent plan apply    <id> [--dry-run] [--yes] [--json]
  selachi-agent stats  [--days N] [--json]   (success rate, tokens and cost per profile/agent/model)
  selachi-agent problems [--limit N] [--run ID] [--json]   (problem reports from delegated runs)
  selachi-agent status <run_id> [--json]
  selachi-agent result <run_id> [--json]
  selachi-agent show   <run_id> [--follow] [--no-prompt] [--json]   (the prompt sent and what the agent did: messages, tools, commands)
  selachi-agent cancel <run_id> [--json]
  selachi-agent diff   <run_id> [--stat]
  selachi-agent apply  <run_id> [--dry-run] [--yes] [--json]
  selachi-agent mcp                                        MCP server on stdio (for Claude Code, Antigravity...)

RUN OPTIONS
  --profile <name>          subagent profile (%APPDATA%\\Selachi\\agents\\*.toml or <project>\\.selachi\\agents\\*.toml);
                            it can only narrow the limits, never raise them
  --agent <name>            agent to use (overrides the profile's)
  --cwd <dir>               project directory (default: the current directory)
  --model <name>            model for the agent (a family such as gemini-4-neon, or a full id such as gemini-4-neon-medium);
                            checked against what the agent itself lists (`list --models`)
  --effort <level>          low | medium | high | xhigh | max, separate from the model; the harness maps the pair to the
                            agent's real id (agy: gemini-4-neon + medium = gemini-4-neon-medium) and refuses what it does not offer
  --wait-for-background <b> true (default) | false: a turn that ends while a command is still running gets one automatic
                            follow-up to wait for it, and is an error (not done) if it is still unfinished
  --permission <mode>       read-only (default) | ask | accept-edits.  Never more than the calling session
                            (SELACHI_PARENT_PERMISSION, default read-only); full is never delegable
  --worktree                run in a new git worktree + branch, apply the result later with `apply`
  --timeout <time>          90, 90s, 15m, 1h (default 15m)
  --budget-tokens <n>       stop the agent after n billable tokens
  --approvals <mode>        how the agent's commands are approved: ask (default, everything goes to Selachi's
                            attention queue) | allowlist (the profile's allowed_commands are approved on their
                            own) | auto (nothing is asked). Never above [delegation] approvals nor the profile's;
                            git push/commit/reset --hard, rm -rf outside the project, credential files... are
                            always denied
  --json                    machine-readable result
  --prompt \"<extra>\"        (continue) instruction appended to the handoff; - reads it from stdin
  --cancel-previous         (continue) stop the previous run first when it is still in flight

ENVIRONMENT
  SELACHI_PARENT_PERMISSION   permission of the calling session (read-only | ask | accept-edits | full)
  SELACHI_DELEGATION_DEPTH    delegation depth of the calling session (0 = top level; max 2)
  SELACHI_PARENT_THREAD       chat thread id of the calling session (links the child thread to it)
  SELACHI_PARENT_TAB          terminal tab id of the calling session
  SELACHI_DATA_DIR            data folder (default %APPDATA%\\Selachi)

EXIT CODES
  0 ok   1 run failed   2 usage error   3 refused by a rule   4 timed out   5 cancelled   6 token budget exceeded
";

/// A parsed command line.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Help,
    Version,
    List {
        json: bool,
        models: bool,
        refresh: bool,
    },
    Run(RunArgs),
    Continue(ContinueArgs),
    Profiles(ProfilesCmd),
    Team(TeamCmd),
    Plan(PlanCmd),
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
    Diff {
        id: String,
        stat: bool,
    },
    Apply {
        id: String,
        dry_run: bool,
        yes: bool,
        json: bool,
    },
    /// MCP server on stdio.
    Mcp,
}

/// Arguments of `run`.
#[derive(Debug, Clone, PartialEq)]
pub struct RunArgs {
    /// `None` only with a profile (its agent applies).
    pub agent: Option<String>,
    /// Subagent profile name.
    pub profile: Option<String>,
    /// `-` means "read stdin".
    pub prompt: String,
    pub cwd: Option<PathBuf>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `--wait-for-background`; `None` = the profile's / the default (true).
    pub wait_for_background: Option<bool>,
    pub permission: Permission,
    /// `--permission` was given (with a profile it can only narrow the profile's).
    pub permission_explicit: bool,
    pub worktree: bool,
    pub timeout: Option<Duration>,
    pub budget_tokens: Option<u64>,
    /// `--approvals`: can only lower the configured mode.
    pub approvals: Option<ApprovalMode>,
    /// `--allow-command <glob>` (repeatable): shell commands approved on their own with `--approvals allowlist`.
    pub allowed_commands: Vec<String>,
    pub json: bool,
    /// Hidden: print `SELACHI_RUN_ID=<id>` on stderr as soon as the run exists (used by `mcp`).
    pub announce_run_id: bool,
}

/// Arguments of `continue`.
#[derive(Debug, Clone, PartialEq)]
pub struct ContinueArgs {
    /// The run to take over from.
    pub run_id: String,
    /// `None` = the previous run's agent.
    pub agent: Option<String>,
    /// `None` = the previous run's profile.
    pub profile: Option<String>,
    /// `None` = the previous run's model.
    pub model: Option<String>,
    /// `None` = the previous run's effort.
    pub effort: Option<String>,
    /// Extra instruction appended to the handoff (`-` = stdin).
    pub prompt: String,
    pub cwd: Option<PathBuf>,
    /// `None` = the previous run's permission.
    pub permission: Option<Permission>,
    /// `Some(true)` only when `--worktree` was given: otherwise continue in the same directory.
    pub worktree: Option<bool>,
    pub timeout: Option<Duration>,
    pub budget_tokens: Option<u64>,
    pub approvals: Option<ApprovalMode>,
    pub allowed_commands: Vec<String>,
    pub wait_for_background: Option<bool>,
    pub cancel_previous: bool,
    pub json: bool,
    /// Hidden: print `SELACHI_RUN_ID=<id>` on stderr as soon as the run exists (used by `mcp`).
    pub announce_run_id: bool,
}

/// `90`, `90s`, `15m`, `1h`.
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let (num, mult) = match s.chars().last() {
        Some('s') => (&s[..s.len() - 1], 1),
        Some('m') => (&s[..s.len() - 1], 60),
        Some('h') => (&s[..s.len() - 1], 3600),
        _ => (s, 1),
    };
    let n: u64 = num
        .trim()
        .parse()
        .map_err(|_| format!("`{s}` is not a duration (use 90, 90s, 15m or 1h)"))?;
    if n == 0 {
        return Err("the timeout must be greater than zero".into());
    }
    Ok(Duration::from_secs(n.saturating_mul(mult)))
}

/// Parse the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Command, String> {
    let mut it = args.iter().peekable();
    let Some(sub) = it.next() else {
        return Ok(Command::Help);
    };
    let sub = sub.as_str();
    if matches!(sub, "-h" | "--help" | "help") {
        return Ok(Command::Help);
    }
    if matches!(sub, "-V" | "--version" | "version") {
        return Ok(Command::Version);
    }

    // flags: `--name value` or `--name=value`; everything else is positional
    let mut positional: Vec<String> = Vec::new();
    let mut flags: Vec<(String, Option<String>)> = Vec::new();
    let value_flags = [
        "--cwd",
        "--model",
        "--effort",
        "--wait-for-background",
        "--permission",
        "--timeout",
        "--budget-tokens",
        "--approvals",
        "--profile",
        "--agent",
        "--from",
        "--only",
        "--allow-command",
        "--files",
        "--prompt",
    ];
    let mut only_positional = false;
    while let Some(a) = it.next() {
        if only_positional || !a.starts_with("--") {
            positional.push(a.clone());
            continue;
        }
        if a == "--" {
            only_positional = true;
            continue;
        }
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (a.clone(), None),
        };
        if value_flags.contains(&name.as_str()) {
            let v = match inline {
                Some(v) => v,
                None => it
                    .next()
                    .cloned()
                    .ok_or_else(|| format!("{name} needs a value"))?,
            };
            flags.push((name, Some(v)));
        } else {
            if inline.is_some() {
                return Err(format!("{name} does not take a value"));
            }
            flags.push((name, None));
        }
    }
    let has = |n: &str| flags.iter().any(|(f, _)| f == n);
    let val = |n: &str| {
        flags
            .iter()
            .rev()
            .find(|(f, _)| f == n)
            .and_then(|(_, v)| v.clone())
    };
    let allowed: &[&str] = match sub {
        "list" => &["--json", "--models", "--refresh"],
        "run" => &[
            "--cwd",
            "--model",
            "--effort",
            "--wait-for-background",
            "--permission",
            "--worktree",
            "--timeout",
            "--budget-tokens",
            "--approvals",
            "--json",
            "--announce-run-id",
            "--profile",
            "--agent",
            "--allow-command",
        ],
        "status" | "result" | "cancel" => &["--json"],
        "continue" => &[
            "--cwd",
            "--model",
            "--effort",
            "--wait-for-background",
            "--permission",
            "--worktree",
            "--timeout",
            "--budget-tokens",
            "--approvals",
            "--json",
            "--announce-run-id",
            "--profile",
            "--agent",
            "--allow-command",
            "--prompt",
            "--cancel-previous",
        ],
        "diff" => &["--stat"],
        "apply" => &["--dry-run", "--yes", "--json"],
        "mcp" => &[],
        "profiles" => &[], // validated per action by `profiles::cli::parse`
        "team" => &[],     // validated per action by `teams::cli::parse`
        "plan" => &[],     // validated per action by `plan::cli::parse`
        other => {
            return Err(format!(
                "unknown command `{other}`; see `selachi-agent --help`"
            ))
        }
    };
    if sub == "profiles" {
        return profiles_cli::parse(positional, &flags).map(Command::Profiles);
    }
    if sub == "team" {
        return teams_cli::parse(positional, &flags).map(Command::Team);
    }
    if sub == "plan" {
        return plan_cli::parse(positional, &flags).map(Command::Plan);
    }
    if let Some((bad, _)) = flags.iter().find(|(f, _)| !allowed.contains(&f.as_str())) {
        return Err(format!("`{sub}` does not take {bad}"));
    }
    let one_id = |positional: &[String]| -> Result<String, String> {
        match positional {
            [id] => Ok(id.clone()),
            [] => Err(format!("`{sub}` needs a run id")),
            _ => Err(format!("`{sub}` takes a single run id")),
        }
    };

    Ok(match sub {
        "list" => {
            if !positional.is_empty() {
                return Err("`list` takes no arguments".into());
            }
            if has("--refresh") && !has("--models") {
                return Err("`list --refresh` needs --models".into());
            }
            Command::List {
                json: has("--json"),
                models: has("--models"),
                refresh: has("--refresh"),
            }
        }
        "run" => {
            let profile = val("--profile");
            let mut p = positional.into_iter();
            // the agent is the first word unless `--agent` or a profile supplies it
            let agent = match (val("--agent"), &profile) {
                (Some(a), _) => Some(a),
                (None, Some(_)) => None,
                (None, None) => Some(p.next().ok_or(
                    "`run` needs an agent (claude, codex, opencode, gemini, agy) or --profile, and a prompt",
                )?),
            };
            let prompt = p.collect::<Vec<_>>().join(" ");
            if prompt.trim().is_empty() {
                return Err("`run` needs a prompt (use - to read it from stdin)".into());
            }
            Command::Run(build_run_args(&flags, agent, profile, prompt)?)
        }
        "continue" => {
            let run_id = one_id(&positional)?;
            Command::Continue(build_continue_args(&flags, run_id)?)
        }
        "mcp" => {
            if !positional.is_empty() {
                return Err("`mcp` takes no arguments (it speaks MCP on stdin/stdout)".into());
            }
            Command::Mcp
        }
        "status" => Command::Status {
            id: one_id(&positional)?,
            json: has("--json"),
        },
        "result" => Command::Result {
            id: one_id(&positional)?,
            json: has("--json"),
        },
        "cancel" => Command::Cancel {
            id: one_id(&positional)?,
            json: has("--json"),
        },
        "diff" => Command::Diff {
            id: one_id(&positional)?,
            stat: has("--stat"),
        },
        "apply" => Command::Apply {
            id: one_id(&positional)?,
            dry_run: has("--dry-run"),
            yes: has("--yes"),
            json: has("--json"),
        },
        _ => unreachable!("filtered above"),
    })
}

/// The options of `run` (and of `profiles dry-run`) over the parsed flags.
pub(crate) fn build_run_args(
    flags: &[(String, Option<String>)],
    agent: Option<String>,
    profile: Option<String>,
    prompt: String,
) -> Result<RunArgs, String> {
    let has = |n: &str| flags.iter().any(|(f, _)| f == n);
    let val = |n: &str| {
        flags
            .iter()
            .rev()
            .find(|(f, _)| f == n)
            .and_then(|(_, v)| v.clone())
    };
    let permission = match val("--permission") {
        Some(v) => Permission::parse(&v)
            .ok_or_else(|| format!("unknown permission `{v}` (read-only, ask, accept-edits)"))?,
        None => Permission::ReadOnly,
    };
    Ok(RunArgs {
        agent,
        profile,
        prompt,
        cwd: val("--cwd").map(PathBuf::from),
        model: val("--model"),
        effort: val("--effort"),
        wait_for_background: val("--wait-for-background")
            .map(|v| match v.trim().to_ascii_lowercase().as_str() {
                "true" | "yes" | "1" | "on" => Ok(true),
                "false" | "no" | "0" | "off" => Ok(false),
                _ => Err(format!("--wait-for-background `{v}` must be true or false")),
            })
            .transpose()?,
        permission,
        permission_explicit: has("--permission"),
        worktree: has("--worktree"),
        timeout: val("--timeout").map(|v| parse_duration(&v)).transpose()?,
        budget_tokens: val("--budget-tokens")
            .map(|v| {
                v.replace('_', "")
                    .parse::<u64>()
                    .map_err(|_| format!("--budget-tokens `{v}` is not a number"))
            })
            .transpose()?,
        approvals: val("--approvals")
            .map(|v| {
                ApprovalMode::parse(&v)
                    .ok_or_else(|| format!("unknown --approvals `{v}` (ask, allowlist, auto)"))
            })
            .transpose()?,
        allowed_commands: flags
            .iter()
            .filter(|(f, _)| f == "--allow-command")
            .filter_map(|(_, v)| v.clone())
            .collect(),
        json: has("--json"),
        announce_run_id: has("--announce-run-id"),
    })
}

/// The options of `continue` over the parsed flags.
fn build_continue_args(
    flags: &[(String, Option<String>)],
    run_id: String,
) -> Result<ContinueArgs, String> {
    let has = |n: &str| flags.iter().any(|(f, _)| f == n);
    let val = |n: &str| {
        flags
            .iter()
            .rev()
            .find(|(f, _)| f == n)
            .and_then(|(_, v)| v.clone())
    };
    let permission =
        match val("--permission") {
            Some(v) => Some(Permission::parse(&v).ok_or_else(|| {
                format!("unknown permission `{v}` (read-only, ask, accept-edits)")
            })?),
            None => None,
        };
    Ok(ContinueArgs {
        run_id,
        agent: val("--agent"),
        profile: val("--profile"),
        model: val("--model"),
        effort: val("--effort"),
        prompt: val("--prompt").unwrap_or_default(),
        cwd: val("--cwd").map(PathBuf::from),
        permission,
        worktree: has("--worktree").then_some(true),
        timeout: val("--timeout").map(|v| parse_duration(&v)).transpose()?,
        budget_tokens: val("--budget-tokens")
            .map(|v| {
                v.replace('_', "")
                    .parse::<u64>()
                    .map_err(|_| format!("--budget-tokens `{v}` is not a number"))
            })
            .transpose()?,
        approvals: val("--approvals")
            .map(|v| {
                ApprovalMode::parse(&v)
                    .ok_or_else(|| format!("unknown --approvals `{v}` (ask, allowlist, auto)"))
            })
            .transpose()?,
        allowed_commands: flags
            .iter()
            .filter(|(f, _)| f == "--allow-command")
            .filter_map(|(_, v)| v.clone())
            .collect(),
        wait_for_background: val("--wait-for-background")
            .map(|v| match v.trim().to_ascii_lowercase().as_str() {
                "true" | "yes" | "1" | "on" => Ok(true),
                "false" | "no" | "0" | "off" => Ok(false),
                _ => Err(format!("--wait-for-background `{v}` must be true or false")),
            })
            .transpose()?,
        cancel_previous: has("--cancel-previous"),
        json: has("--json"),
        announce_run_id: has("--announce-run-id"),
    })
}

pub(crate) fn harness(export_env: bool) -> Result<Harness, String> {
    crate::fake::apply_env(Harness::builder().export_child_env(export_env))?.build()
}

/// The harness of `run`: also announces the run id when asked to.
fn run_harness(announce: bool) -> Result<Harness, String> {
    let mut b = Harness::builder().export_child_env(true);
    if announce {
        b = b.on_started(std::sync::Arc::new(|id: &str| {
            use std::io::Write as _;
            let mut e = std::io::stderr();
            let _ = writeln!(e, "{}{id}", crate::mcp::runs::RUN_ID_MARKER);
            let _ = e.flush();
        }));
    }
    crate::fake::apply_env(b)?.build()
}

/// Run the CLI. Returns the process exit code.
pub fn run_cli(args: &[String]) -> i32 {
    // `stats` owns its own flags (Spanish help, `--days`); it reads the registry and runs nothing.
    if let Some(("stats", rest)) = args.split_first().map(|(a, r)| (a.as_str(), r)) {
        return crate::stats::stats_cli(rest);
    }
    // `show` reads the prompt and the events log of a run; it owns its flags (`--follow`).
    if let Some(("show", rest)) = args.split_first().map(|(a, r)| (a.as_str(), r)) {
        return crate::transcript::show_cli(rest);
    }
    // `problems` owns its own flags too (`--limit`, `--run`, `--json`); it only reads the store.
    if let Some(("problems", rest)) = args.split_first().map(|(a, r)| (a.as_str(), r)) {
        return crate::problems::problems_cli(rest);
    }
    let cmd = match parse(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("selachi-agent: {e}\n(see `selachi-agent --help`)");
            return 2;
        }
    };
    match cmd {
        Command::Help => {
            print!("{USAGE}");
            0
        }
        Command::Version => {
            println!("selachi-agent {}", env!("CARGO_PKG_VERSION"));
            0
        }
        other => match execute(other) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("selachi-agent: {e}");
                1
            }
        },
    }
}

fn execute(cmd: Command) -> Result<i32, String> {
    match cmd {
        Command::Help | Command::Version => Ok(0),
        Command::List {
            json,
            models,
            refresh,
        } => {
            let h = harness(false)?;
            warn_config(&h);
            let list = list_agents(
                h.config(),
                h.caller(),
                h.usage_probe().as_ref(),
                h.data_dir(),
                match (models, refresh) {
                    (false, _) => ModelsMode::Off,
                    (true, false) => ModelsMode::Cached,
                    (true, true) => ModelsMode::Refresh,
                },
            );
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&list).map_err(|e| e.to_string())?
                );
            } else {
                print!("{}", list.to_text());
            }
            Ok(0)
        }
        Command::Mcp => Ok(crate::mcp::run_stdio()),
        Command::Profiles(p) => profiles_cli::execute(p),
        Command::Team(t) => teams_cli::execute(t),
        Command::Plan(p) => plan_cli::execute(p),
        Command::Run(a) => {
            let h = run_harness(a.announce_run_id)?;
            warn_config(&h);
            let prompt = if a.prompt.trim() == "-" {
                let mut s = String::new();
                std::io::stdin()
                    .read_to_string(&mut s)
                    .map_err(|e| format!("cannot read the prompt from stdin: {e}"))?;
                s
            } else {
                a.prompt.clone()
            };
            let cwd = match a.cwd.clone() {
                Some(c) => c,
                None => std::env::current_dir().map_err(|e| e.to_string())?,
            };
            let mut req = RunRequest::new(a.agent.unwrap_or_default(), prompt, cwd);
            req.profile = a.profile;
            req.model = a.model;
            req.effort = a.effort;
            req.wait_for_background = a.wait_for_background;
            req.permission = a.permission;
            req.permission_explicit = a.permission_explicit;
            req.worktree = a.worktree;
            req.timeout = a.timeout;
            req.budget_tokens = a.budget_tokens;
            req.approvals = a.approvals;
            req.allowed_commands = a.allowed_commands;
            let result = h.run(req);
            // delegated agents cannot call MCP tools: keep any `## Problemas del entorno` they wrote
            if let Some(id) = result.run_id.as_deref() {
                crate::problems::capture_run(
                    h.data_dir(),
                    id,
                    result.agent.as_deref(),
                    &result.summary,
                );
            }
            // not println!: when the caller (the MCP server) is gone the run is already saved, and a
            // closed pipe must not turn into a panic
            let mut out = std::io::stdout();
            let _ = if a.json {
                writeln!(out, "{}", result.to_json())
            } else {
                write!(out, "{}", result.to_text())
            };
            let _ = out.flush();
            Ok(result.status.exit_code())
        }
        Command::Continue(a) => {
            let h = run_harness(a.announce_run_id)?;
            warn_config(&h);
            let extra = if a.prompt.trim() == "-" {
                let mut s = String::new();
                std::io::stdin()
                    .read_to_string(&mut s)
                    .map_err(|e| format!("cannot read the extra prompt from stdin: {e}"))?;
                s
            } else {
                a.prompt.clone()
            };
            let mut c = ContinueRequest::new(a.run_id);
            c.agent = a.agent;
            c.profile = a.profile;
            c.model = a.model;
            c.effort = a.effort;
            c.prompt = extra;
            c.cwd = a.cwd;
            c.permission = a.permission;
            c.worktree = a.worktree;
            c.timeout = a.timeout;
            c.budget_tokens = a.budget_tokens;
            c.approvals = a.approvals;
            c.allowed_commands = (!a.allowed_commands.is_empty()).then_some(a.allowed_commands);
            c.wait_for_background = a.wait_for_background;
            c.cancel_previous = a.cancel_previous;
            let result = h.continue_run(c)?;
            if let Some(id) = result.run_id.as_deref() {
                crate::problems::capture_run(
                    h.data_dir(),
                    id,
                    result.agent.as_deref(),
                    &result.summary,
                );
            }
            let mut out = std::io::stdout();
            let _ = if a.json {
                writeln!(out, "{}", result.to_json())
            } else {
                write!(out, "{}", result.to_text())
            };
            let _ = out.flush();
            Ok(result.status.exit_code())
        }
        Command::Status { id, json } => {
            let s = harness(false)?.status(&id)?;
            if json {
                println!("{}", s.to_json());
            } else {
                print!("{}", s.to_text());
            }
            Ok(0)
        }
        Command::Result { id, json } => {
            let r = harness(false)?.result(&id)?;
            if json {
                println!("{}", r.to_json());
            } else {
                print!("{}", r.to_text());
            }
            Ok(if r.status == RunStatus::Done {
                0
            } else {
                r.status.exit_code()
            })
        }
        Command::Cancel { id, json } => {
            let out = harness(false)?.cancel(&id)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "{}",
                    match &out {
                        CancelOutcome::AlreadyFinished { status } =>
                            format!("run {id} had already finished ({})", status.as_str()),
                        CancelOutcome::Cancelled => format!("run {id} cancelled"),
                        CancelOutcome::Killed =>
                            format!("run {id} cancelled (its runner had to be killed)"),
                    }
                );
            }
            Ok(0)
        }
        Command::Diff { id, stat } => {
            let h = harness(false)?;
            let diff = h.diff(&id)?;
            if stat {
                println!("{}", crate::output::diff_stat_of(&diff).text);
            } else {
                // what is shown is redacted; `apply` uses the exact patch
                print!("{}", store::redact(&diff).text);
            }
            Ok(0)
        }
        Command::Apply {
            id,
            dry_run,
            yes,
            json,
        } => apply_command(&harness(false)?, &id, dry_run, yes, json),
    }
}

pub(crate) fn warn_config(h: &Harness) {
    if let Some(w) = h.config_warning() {
        eprintln!("selachi-agent: warning: {w}");
    }
}

fn ask(prompt: &str) -> Option<String> {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).ok()?;
    Some(line.trim().to_string())
}

fn apply_command(
    h: &Harness,
    id: &str,
    dry_run: bool,
    yes: bool,
    json: bool,
) -> Result<i32, String> {
    let mut plan = h.apply_plan(id)?;
    if dry_run {
        plan.dry_run = true;
        if json {
            println!("{}", plan.to_json());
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
        let answer = ask(question).unwrap_or_default();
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
    let report = h.apply(id, confirmation)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "applied {} file(s) to {}",
            report.files.len(),
            report.target
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Command, String> {
        parse(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("90").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("90s").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("15m").unwrap(), Duration::from_secs(900));
        assert_eq!(parse_duration("1h").unwrap(), Duration::from_secs(3600));
        assert!(parse_duration("0").is_err());
        assert!(parse_duration("soon").is_err());
    }

    #[test]
    fn run_command_line() {
        let args: Vec<String> = [
            "run",
            "codex",
            "--cwd",
            "C:/p",
            "--permission=accept-edits",
            "--worktree",
            "--timeout",
            "5m",
            "--budget-tokens",
            "50_000",
            "--json",
            "revisa",
            "los",
            "tests",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let Command::Run(a) = parse(&args).unwrap() else {
            panic!("not run")
        };
        assert_eq!(a.agent.as_deref(), Some("codex"));
        assert!(a.permission_explicit && a.profile.is_none());
        assert_eq!(a.prompt, "revisa los tests");
        assert_eq!(a.cwd, Some(PathBuf::from("C:/p")));
        assert_eq!(a.permission, Permission::AcceptEdits);
        assert!(a.worktree && a.json);
        assert_eq!(a.timeout, Some(Duration::from_secs(300)));
        assert_eq!(a.budget_tokens, Some(50_000));
        assert_eq!(a.approvals, None);
    }

    #[test]
    fn approvals_flag() {
        let Command::Run(a) = p("run codex --approvals auto hola").unwrap() else {
            panic!()
        };
        assert_eq!(a.approvals, Some(ApprovalMode::Auto));
        let Command::Run(a) = p("run codex --approvals=allowlist hola").unwrap() else {
            panic!()
        };
        assert_eq!(a.approvals, Some(ApprovalMode::Allowlist));
        assert!(p("run codex --approvals yolo hola")
            .unwrap_err()
            .contains("--approvals"));
        assert!(p("run codex --approvals").is_err());
    }

    #[test]
    fn defaults_and_errors() {
        let Command::Run(a) = p("run claude hola").unwrap() else {
            panic!()
        };
        assert_eq!(
            (a.permission, a.worktree, a.timeout, a.model),
            (Permission::ReadOnly, false, None, None)
        );
        assert!(p("run codex").is_err(), "a prompt is required");
        assert!(p("run").is_err());
        assert!(p("run codex --permission root x").is_err());
        assert!(p("run codex --bogus x").unwrap_err().contains("--bogus"));
        assert!(p("status").is_err());
        assert!(p("status 1 2").is_err());
        assert!(p("frobnicate").is_err());
        assert!(p("list extra").is_err());
        assert_eq!(p("").unwrap(), Command::Help);
        assert_eq!(p("--help").unwrap(), Command::Help);
        assert_eq!(
            p("list --json --models").unwrap(),
            Command::List {
                json: true,
                models: true,
                refresh: false
            }
        );
        assert_eq!(
            p("apply 7 --dry-run").unwrap(),
            Command::Apply {
                id: "7".into(),
                dry_run: true,
                yes: false,
                json: false
            }
        );
        assert_eq!(
            p("diff 3 --stat").unwrap(),
            Command::Diff {
                id: "3".into(),
                stat: true
            }
        );
    }

    #[test]
    fn continue_command_line() {
        let args: Vec<String> = [
            "continue",
            "12",
            "--agent",
            "opencode",
            "--model",
            "deepseek",
            "--prompt",
            "termina los tests",
            "--permission=accept-edits",
            "--approvals",
            "auto",
            "--cancel-previous",
            "--json",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let Command::Continue(a) = parse(&args).unwrap() else {
            panic!("not continue")
        };
        assert_eq!(a.run_id, "12");
        assert_eq!(a.agent.as_deref(), Some("opencode"));
        assert_eq!(a.model.as_deref(), Some("deepseek"));
        assert_eq!(a.prompt, "termina los tests");
        assert_eq!(a.permission, Some(Permission::AcceptEdits));
        assert_eq!(a.approvals, Some(ApprovalMode::Auto));
        assert!(a.cancel_previous && a.json && a.worktree.is_none());
        assert!(p("continue").is_err(), "a run id is required");
        assert!(p("continue 1 2").is_err());
        // the extra prompt is a `continue` option, not a `run` one
        assert!(p("run codex --prompt x hola").is_err());
    }

    #[test]
    fn double_dash_ends_flags() {
        let args: Vec<String> = ["run", "codex", "--", "--json", "is", "text"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let Command::Run(a) = parse(&args).unwrap() else {
            panic!()
        };
        assert_eq!(a.prompt, "--json is text");
        assert!(!a.json);
    }
}
