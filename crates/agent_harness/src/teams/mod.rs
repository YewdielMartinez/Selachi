//! Teams of specialised agents (PLAN ola 11): user-defined **roles** and **teams**; one task sent to a
//! team goes to each of its roles, every one working from its own point of view.
//!
//! A role is a subagent [profile](crate::profiles) plus what makes it a team member (`role`, `focus`,
//! `output`, `when`); there is no parallel system: every role run is an ordinary `selachi-agent run`
//! (policy, limits, worktree, approvals, redaction, events log) and a role can only narrow what its
//! profile, `[delegation]` and the calling session allow.
//!
//! # Files
//!
//! Strict TOML (an unknown key is an error), global and per project like profiles; a project file
//! overrides a global one **by name** (case-insensitive):
//!
//! * teams: `%APPDATA%\Selachi\teams\*.toml` and `<project>\.selachi\teams\*.toml`
//! * roles: `%APPDATA%\Selachi\teams\roles\*.toml` and `<project>\.selachi\teams\roles\*.toml`
//!
//! ```toml
//! # roles\tester.toml
//! name = "tester"                       # required, the key teams use
//! role = "Tester"                       # visible name (default: name)
//! description = "Looks for missing and weak tests"
//! focus = "Find untested paths, flaky tests and missing edge cases."   # what it reviews or does
//! output = "A list of findings: severity, file:line, why, the test to add."  # how it reports
//! when = ["**/*.rs", "tests/**"]        # optional: run only if one of the touched files matches
//! profile = "Tests"                     # optional: a subagent profile (its instructions, limits, tools)
//! agent = "claude"                      # claude | codex | opencode | gemini | agy | acp:<command>; required without a profile
//! model = "sonnet"                      # optional
//! effort = "high"                       # optional
//! permission = "read-only"              # optional (default read-only): read-only | ask | accept-edits
//! worktree = false                      # optional; an editing role always gets its own worktree
//! timeout = "20m"                       # optional
//! budget_tokens = 200000                # optional: billable tokens of this role
//! approvals = "allowlist"               # optional: ask | allowlist | auto (never above [delegation])
//! allowed_commands = ["cargo test *"]   # optional: commands approved on their own with approvals = "allowlist"
//! ```
//!
//! ```toml
//! # teams\revision.toml
//! name = "Revisión completa"
//! description = "Backend lo cambia; tester y seguridad revisan el diff; buenas prácticas resume"
//! mode = "review"                       # broadcast | review | synthesis
//! roles = ["backend", "tester", "ciberseguridad"]
//! executor = "backend"                  # review mode: the role that changes the code
//! synthesizer = "buenas-practicas"      # optional: the role that merges the reports (else the orchestrator does)
//! max_concurrent = 3                    # optional (default 3, at most [delegation] max_concurrent)
//! budget_tokens = 900000                # optional: the sum of every role
//! ```
//!
//! # Modes
//!
//! * `broadcast` (difusión): the same task to every role in parallel, an editing role in its own worktree.
//! * `review` (revisión): the `executor` changes the code (own worktree); then the other roles review its
//!   diff (they get the diff and the executor's report) in parallel.
//! * `synthesis` (síntesis): like `broadcast`, then the reports are merged: by the `synthesizer` role, or,
//!   without one, handed to the orchestrator that called (the result carries the merged prompt).
//!   `synthesizer` also works with the other two modes.

pub mod cli;
pub mod engine;
pub mod glob;
pub mod record;
pub mod templates;

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agents::canonical_name;
use crate::approval_policy::{pattern_problem as command_pattern_problem, ApprovalMode};
use crate::cli::parse_duration;
use crate::policy::Permission;
use crate::profiles::{TimeoutValue, MAX_NAME_CHARS};

pub use record::{Phase, RoleEntry, RoleState, Synthesis, TeamOfRun, TeamRecord, TeamStatus};

/// Biggest team or role file read.
pub const MAX_FILE_BYTES: u64 = 128 * 1024;
/// Most files read from one folder.
pub const MAX_FILES_PER_DIR: usize = 200;
/// Most roles one team lists.
pub const MAX_ROLES_PER_TEAM: usize = 12;
/// Longest `focus` / `output`, in characters.
pub const MAX_TEXT_CHARS: usize = 16_000;
/// Most `when` globs of a role.
pub const MAX_WHEN: usize = 50;
/// Default and largest team concurrency.
pub const DEFAULT_TEAM_CONCURRENT: usize = 3;
pub const MAX_TEAM_CONCURRENT: usize = 8;

/// Where a team or role came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Global,
    Project,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Project => "project",
        }
    }
}

/// How a team runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Broadcast,
    Review,
    Synthesis,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Broadcast => "broadcast",
            Mode::Review => "review",
            Mode::Synthesis => "synthesis",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "broadcast" | "difusion" | "difusión" => Mode::Broadcast,
            "review" | "revision" | "revisión" => Mode::Review,
            "synthesis" | "sintesis" | "síntesis" => Mode::Synthesis,
            _ => return None,
        })
    }
}

/// Why a file is not usable: every problem found, each a sentence that says what to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamError {
    pub path: PathBuf,
    pub problems: Vec<String>,
}

impl fmt::Display for TeamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.problems.join("; "))
    }
}

impl std::error::Error for TeamError {}

impl TeamError {
    fn one(path: &Path, problem: impl Into<String>) -> TeamError {
        TeamError {
            path: path.to_path_buf(),
            problems: vec![problem.into()],
        }
    }
}

fn has_control(s: &str) -> bool {
    s.chars().any(|c| c.is_control())
}

fn parse_toml<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T, String> {
    toml::from_str(text).map_err(|e| {
        let msg = e.message().to_string();
        match e.span() {
            Some(span) => {
                let line = text[..span.start.min(text.len())].matches('\n').count() + 1;
                format!("line {line}: {msg}")
            }
            None => msg,
        }
    })
}

fn check_name(name: &str, problems: &mut Vec<String>) -> String {
    let name = name.trim().to_string();
    if name.is_empty() {
        problems.push("`name` is required".into());
    } else if name.chars().count() > MAX_NAME_CHARS || has_control(&name) {
        problems.push(format!(
            "`name` must be 1-{MAX_NAME_CHARS} characters with no line breaks"
        ));
    }
    name
}

// ---------------------------------------------------------------------------
// Roles
// ---------------------------------------------------------------------------

/// A role file as it is on disk (strings still unvalidated).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RoleFile {
    pub name: String,
    /// Visible name.
    pub role: String,
    pub description: String,
    pub focus: String,
    pub output: String,
    pub when: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approvals: Option<String>,
    pub allowed_commands: Vec<String>,
}

/// A validated role.
#[derive(Debug, Clone, PartialEq)]
pub struct Role {
    pub name: String,
    /// Visible name.
    pub label: String,
    pub description: String,
    pub focus: String,
    pub output: String,
    pub when: Vec<String>,
    pub profile: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `None` = the profile's, else read-only.
    pub permission: Option<Permission>,
    pub worktree: Option<bool>,
    pub timeout: Option<Duration>,
    pub budget_tokens: Option<u64>,
    pub approvals: Option<ApprovalMode>,
    pub allowed_commands: Vec<String>,
    pub scope: Scope,
    pub path: PathBuf,
    pub shadows_global: bool,
}

impl RoleFile {
    pub fn parse(text: &str) -> Result<RoleFile, String> {
        parse_toml(text)
    }

    pub fn validate(&self, path: &Path, scope: Scope) -> Result<Role, TeamError> {
        let mut problems: Vec<String> = Vec::new();
        let name = check_name(&self.name, &mut problems);
        let label = {
            let l = self.role.trim();
            if l.is_empty() {
                name.clone()
            } else if l.chars().count() > MAX_NAME_CHARS || has_control(l) {
                problems.push(format!(
                    "`role` must be 1-{MAX_NAME_CHARS} characters with no line breaks"
                ));
                name.clone()
            } else {
                l.to_string()
            }
        };
        for (field, text) in [("focus", &self.focus), ("output", &self.output)] {
            if text.chars().count() > MAX_TEXT_CHARS {
                problems.push(format!(
                    "`{field}` is longer than {MAX_TEXT_CHARS} characters"
                ));
            }
        }
        if self.focus.trim().is_empty() {
            problems.push("`focus` is required: say what this role looks at or does".into());
        }
        if self.when.len() > MAX_WHEN {
            problems.push(format!("`when` has more than {MAX_WHEN} entries"));
        }
        for (i, w) in self.when.iter().enumerate() {
            if let Some(why) = glob::pattern_problem(w) {
                problems.push(format!("when[{i}] = {w:?} {why}"));
            }
        }
        let profile = self
            .profile
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string);
        if profile
            .as_deref()
            .is_some_and(|p| p.chars().count() > MAX_NAME_CHARS || has_control(p))
        {
            problems.push("`profile` must be the name of a subagent profile".into());
        }
        let agent = self
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_string);
        match &agent {
            None if profile.is_none() => problems.push(
                "a role needs a `profile` (a subagent profile) or an `agent` (claude, codex, opencode, gemini, agy or acp:<command>)"
                    .into(),
            ),
            Some(a) if canonical_name(a).is_none() => match a.strip_prefix("acp:") {
                Some(cmd) if !cmd.trim().is_empty() && !has_control(cmd) => {}
                _ => problems.push(format!(
                    "`agent` = {a:?} is not claude, codex, opencode, gemini, agy or acp:<command>"
                )),
            },
            _ => {}
        }
        let model = self
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string);
        if model
            .as_deref()
            .is_some_and(|m| m.len() > 100 || has_control(m) || m.starts_with('-'))
        {
            problems.push(
                "`model` must be a model name (<= 100 characters, not starting with `-`)".into(),
            );
        }
        let effort = self
            .effort
            .as_deref()
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| !e.is_empty());
        if let Some(e) = &effort {
            if !agents_driver::EFFORT_LEVELS.contains(&e.as_str()) {
                problems.push(format!(
                    "`effort` = {e:?} must be one of {}",
                    agents_driver::EFFORT_LEVELS.join(", ")
                ));
            }
        }
        let permission = match self.permission.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(p) => match Permission::parse(p) {
                Some(Permission::Full) => {
                    problems.push(
                        "`permission` = \"full\" is never delegable; use read-only, ask or accept-edits"
                            .into(),
                    );
                    None
                }
                Some(perm) => Some(perm),
                None => {
                    problems.push(format!(
                        "`permission` = {p:?} must be read-only, ask or accept-edits"
                    ));
                    None
                }
            },
        };
        let timeout = match &self.timeout {
            None => None,
            Some(TimeoutValue::Secs(0)) => {
                problems.push("`timeout` must be greater than zero".into());
                None
            }
            Some(TimeoutValue::Secs(s)) => Some(Duration::from_secs(*s)),
            Some(TimeoutValue::Text(t)) => match parse_duration(t) {
                Ok(d) => Some(d),
                Err(e) => {
                    problems.push(format!("`timeout`: {e}"));
                    None
                }
            },
        };
        if timeout.is_some_and(|d| d.as_secs() > 86_400) {
            problems.push("`timeout` must be at most 24 hours".into());
        }
        if self.budget_tokens == Some(0) {
            problems.push("`budget_tokens` must be at least 1".into());
        }
        let approvals = match self.approvals.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(a) => match ApprovalMode::parse(a) {
                Some(m) => Some(m),
                None => {
                    problems.push(format!(
                        "`approvals` = {a:?} must be ask, allowlist or auto"
                    ));
                    None
                }
            },
        };
        if self.allowed_commands.len() > 200 {
            problems.push("allowed_commands has more than 200 entries".into());
        }
        for (i, c) in self.allowed_commands.iter().enumerate() {
            if let Some(why) = command_pattern_problem(c) {
                problems.push(format!("allowed_commands[{i}] = {c:?} {why}"));
            }
        }
        if !problems.is_empty() {
            return Err(TeamError {
                path: path.to_path_buf(),
                problems,
            });
        }
        Ok(Role {
            name,
            label,
            description: self.description.trim().to_string(),
            focus: self.focus.trim().to_string(),
            output: self.output.trim().to_string(),
            when: self.when.iter().map(|w| w.trim().to_string()).collect(),
            profile,
            agent,
            model,
            effort,
            permission,
            worktree: self.worktree,
            timeout,
            budget_tokens: self.budget_tokens,
            approvals,
            allowed_commands: self
                .allowed_commands
                .iter()
                .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect(),
            scope,
            path: path.to_path_buf(),
            shadows_global: false,
        })
    }
}

impl Role {
    pub fn from_toml(text: &str, path: &Path, scope: Scope) -> Result<Role, TeamError> {
        RoleFile::parse(text)
            .map_err(|e| TeamError::one(path, format!("not a valid role: {e}")))?
            .validate(path, scope)
    }

    pub fn slug(&self) -> String {
        self.path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// JSON view (`team show --json`, `list_teams`).
    pub fn to_value(&self) -> Value {
        json!({
            "name": self.name,
            "role": self.label,
            "description": self.description,
            "focus": self.focus,
            "output": self.output,
            "when": self.when,
            "profile": self.profile,
            "agent": self.agent,
            "model": self.model,
            "effort": self.effort,
            "permission": self.permission.map(|p| p.as_str()),
            "worktree": self.worktree,
            "timeout_secs": self.timeout.map(|d| d.as_secs()),
            "budget_tokens": self.budget_tokens,
            "approvals": self.approvals.map(|a| a.as_str()),
            "allowed_commands": self.allowed_commands,
            "scope": self.scope.as_str(),
            "path": store::paths::clean_display(&self.path.to_string_lossy()),
            "shadows_global": self.shadows_global,
        })
    }
}

// ---------------------------------------------------------------------------
// Teams
// ---------------------------------------------------------------------------

/// A team file as it is on disk.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TeamFile {
    pub name: String,
    pub description: String,
    pub mode: String,
    pub roles: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub synthesizer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<u64>,
}

/// A validated team (roles still by name; see [`TeamLibrary::resolve`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Team {
    pub name: String,
    pub description: String,
    pub mode: Mode,
    pub roles: Vec<String>,
    pub executor: Option<String>,
    pub synthesizer: Option<String>,
    pub max_concurrent: usize,
    pub budget_tokens: Option<u64>,
    pub scope: Scope,
    pub path: PathBuf,
    pub shadows_global: bool,
}

fn same(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

impl TeamFile {
    pub fn parse(text: &str) -> Result<TeamFile, String> {
        parse_toml(text)
    }

    pub fn validate(&self, path: &Path, scope: Scope) -> Result<Team, TeamError> {
        let mut problems: Vec<String> = Vec::new();
        let name = check_name(&self.name, &mut problems);
        let mode = match self.mode.trim() {
            "" => Mode::Broadcast,
            m => match Mode::parse(m) {
                Some(m) => m,
                None => {
                    problems.push(format!(
                        "`mode` = {m:?} must be broadcast, review or synthesis"
                    ));
                    Mode::Broadcast
                }
            },
        };
        let roles: Vec<String> = self.roles.iter().map(|r| r.trim().to_string()).collect();
        if roles.is_empty() {
            problems.push("`roles` is empty: list the names of the roles in the team".into());
        }
        if roles.len() > MAX_ROLES_PER_TEAM {
            problems.push(format!("a team has at most {MAX_ROLES_PER_TEAM} roles"));
        }
        for (i, r) in roles.iter().enumerate() {
            if r.is_empty() || has_control(r) {
                problems.push(format!("roles[{i}] must be a role name"));
            } else if roles[..i].iter().any(|q| same(q, r)) {
                problems.push(format!("roles[{i}] = {r:?} is listed twice"));
            }
        }
        let opt = |v: &Option<String>| {
            v.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let executor = opt(&self.executor);
        let synthesizer = opt(&self.synthesizer);
        match (&executor, mode) {
            (None, Mode::Review) => problems.push(
                "mode = \"review\" needs an `executor`: the role that changes the code".into(),
            ),
            (Some(e), Mode::Review) if !roles.iter().any(|r| same(r, e)) => {
                problems.push(format!("`executor` = {e:?} is not one of `roles`"))
            }
            (Some(_), m) if m != Mode::Review => {
                problems.push("`executor` only makes sense with mode = \"review\"".into())
            }
            _ => {}
        }
        if mode == Mode::Review && roles.len() < 2 {
            problems.push("a review team needs the executor and at least one reviewer".into());
        }
        if let (Some(s), Some(e)) = (&synthesizer, &executor) {
            if same(s, e) {
                problems.push("`synthesizer` cannot be the `executor`".into());
            }
        }
        let max_concurrent = match self.max_concurrent {
            None => DEFAULT_TEAM_CONCURRENT,
            Some(0) => {
                problems.push("`max_concurrent` must be at least 1".into());
                DEFAULT_TEAM_CONCURRENT
            }
            Some(n) if n > MAX_TEAM_CONCURRENT => {
                problems.push(format!(
                    "`max_concurrent` must be at most {MAX_TEAM_CONCURRENT}"
                ));
                DEFAULT_TEAM_CONCURRENT
            }
            Some(n) => n,
        };
        if self.budget_tokens == Some(0) {
            problems.push("`budget_tokens` must be at least 1".into());
        }
        if !problems.is_empty() {
            return Err(TeamError {
                path: path.to_path_buf(),
                problems,
            });
        }
        Ok(Team {
            name,
            description: self.description.trim().to_string(),
            mode,
            roles,
            executor,
            synthesizer,
            max_concurrent,
            budget_tokens: self.budget_tokens,
            scope,
            path: path.to_path_buf(),
            shadows_global: false,
        })
    }
}

impl Team {
    pub fn from_toml(text: &str, path: &Path, scope: Scope) -> Result<Team, TeamError> {
        TeamFile::parse(text)
            .map_err(|e| TeamError::one(path, format!("not a valid team: {e}")))?
            .validate(path, scope)
    }

    pub fn slug(&self) -> String {
        self.path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    pub fn to_value(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "mode": self.mode.as_str(),
            "roles": self.roles,
            "executor": self.executor,
            "synthesizer": self.synthesizer,
            "max_concurrent": self.max_concurrent,
            "budget_tokens": self.budget_tokens,
            "scope": self.scope.as_str(),
            "path": store::paths::clean_display(&self.path.to_string_lossy()),
            "shadows_global": self.shadows_global,
        })
    }
}

/// A team with its roles found (in the order of `roles`; the synthesizer is separate).
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTeam {
    pub team: Team,
    /// The roles of `roles` (the executor included, the synthesizer excluded).
    pub roles: Vec<Role>,
    pub synthesizer: Option<Role>,
}

impl ResolvedTeam {
    pub fn executor(&self) -> Option<&Role> {
        let e = self.team.executor.as_deref()?;
        self.roles.iter().find(|r| same(&r.name, e))
    }

    /// The roles that review (review mode) or work in parallel (the others), in order.
    pub fn others(&self) -> Vec<&Role> {
        let e = self.team.executor.as_deref();
        self.roles
            .iter()
            .filter(|r| !e.is_some_and(|e| same(&r.name, e)))
            .collect()
    }
}

// ---------------------------------------------------------------------------
// The library: the two folders
// ---------------------------------------------------------------------------

/// What a scan found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Listing {
    pub teams: Vec<Team>,
    pub roles: Vec<Role>,
    /// Files that could not be used, and teams that name a role that does not exist.
    pub errors: Vec<TeamError>,
}

/// The team and role folders of a data dir and a project.
#[derive(Debug, Clone)]
pub struct TeamLibrary {
    pub global_dir: PathBuf,
    pub project_dir: Option<PathBuf>,
    /// `[agent_profiles] project_profiles = false` also ignores project teams.
    pub use_project: bool,
}

/// `<teams dir>\roles`.
pub fn roles_dir(teams_dir: &Path) -> PathBuf {
    teams_dir.join("roles")
}

fn toml_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("toml"))
        })
        .collect();
    files.sort_by_key(|p| p.file_name().map(|n| n.to_ascii_lowercase()));
    files.truncate(MAX_FILES_PER_DIR);
    files
}

fn read_limited(path: &Path) -> Result<String, TeamError> {
    let meta = std::fs::metadata(path)
        .map_err(|e| TeamError::one(path, format!("cannot read it: {e}")))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(TeamError::one(
            path,
            format!(
                "the file is larger than {} KiB; it is a short TOML file",
                MAX_FILE_BYTES / 1024
            ),
        ));
    }
    std::fs::read_to_string(path).map_err(|e| TeamError::one(path, format!("cannot read it: {e}")))
}

/// Scan one folder with `load`, rejecting duplicate names inside it.
fn scan<T>(
    dir: &Path,
    load: impl Fn(&Path) -> Result<T, TeamError>,
    name_of: impl Fn(&T) -> &str,
    what: &str,
) -> (Vec<T>, Vec<TeamError>) {
    let mut items: Vec<T> = Vec::new();
    let mut errors = Vec::new();
    let mut paths: Vec<PathBuf> = Vec::new();
    for path in toml_files(dir) {
        match load(&path) {
            Ok(item) => {
                if let Some(i) = items.iter().position(|q| same(name_of(q), name_of(&item))) {
                    errors.push(TeamError::one(
                        &path,
                        format!(
                            "the {what} name {:?} is already used by {}; names must be unique within a folder",
                            name_of(&item),
                            paths[i].display()
                        ),
                    ));
                } else {
                    paths.push(path);
                    items.push(item);
                }
            }
            Err(e) => errors.push(e),
        }
    }
    (items, errors)
}

impl TeamLibrary {
    pub fn new(data_dir: &Path, project_root: Option<&Path>, use_project: bool) -> TeamLibrary {
        TeamLibrary {
            global_dir: store::paths::teams_dir_in(data_dir),
            project_dir: project_root.map(store::paths::project_teams_dir),
            use_project,
        }
    }

    fn project(&self) -> Option<&PathBuf> {
        self.project_dir.as_ref().filter(|_| self.use_project)
    }

    /// Every usable role and team (project replaces global by name), the unusable files, and the
    /// teams that cannot be resolved.
    pub fn list(&self) -> Listing {
        let load_role =
            |scope| move |p: &Path| read_limited(p).and_then(|t| Role::from_toml(&t, p, scope));
        let load_team =
            |scope| move |p: &Path| read_limited(p).and_then(|t| Team::from_toml(&t, p, scope));
        let mut errors = Vec::new();

        let mut roles: Vec<Role> = Vec::new();
        let mut teams: Vec<Team> = Vec::new();
        if let Some(pd) = self.project() {
            let (r, e) = scan(
                &roles_dir(pd),
                load_role(Scope::Project),
                |r: &Role| &r.name,
                "role",
            );
            roles = r;
            errors.extend(e);
            let (t, e) = scan(pd, load_team(Scope::Project), |t: &Team| &t.name, "team");
            teams = t;
            errors.extend(e);
        }
        let (gr, e) = scan(
            &roles_dir(&self.global_dir),
            load_role(Scope::Global),
            |r: &Role| &r.name,
            "role",
        );
        errors.extend(e);
        for g in gr {
            match roles.iter_mut().find(|r| same(&r.name, &g.name)) {
                Some(p) => p.shadows_global = true,
                None => roles.push(g),
            }
        }
        let (gt, e) = scan(
            &self.global_dir,
            load_team(Scope::Global),
            |t: &Team| &t.name,
            "team",
        );
        errors.extend(e);
        for g in gt {
            match teams.iter_mut().find(|t| same(&t.name, &g.name)) {
                Some(p) => p.shadows_global = true,
                None => teams.push(g),
            }
        }
        roles.sort_by_key(|r| r.name.to_lowercase());
        teams.sort_by_key(|t| t.name.to_lowercase());
        for t in &teams {
            if let Err(e) = resolve(t, &roles) {
                errors.push(e);
            }
        }
        Listing {
            teams,
            roles,
            errors,
        }
    }

    /// A team by name (case-insensitive) or file name, with its roles.
    pub fn find(&self, name: &str) -> Result<ResolvedTeam, String> {
        let l = self.list();
        let want = name.trim().to_lowercase();
        let team = l
            .teams
            .iter()
            .find(|t| t.name.to_lowercase() == want)
            .or_else(|| l.teams.iter().find(|t| t.slug().to_lowercase() == want));
        let Some(team) = team else {
            let names: Vec<&str> = l.teams.iter().map(|t| t.name.as_str()).collect();
            let mut msg = format!("no team named `{}`", name.trim());
            if names.is_empty() {
                msg.push_str(&format!(
                    " (none found in {}{}; `selachi-agent team init` writes starter roles and teams)",
                    self.global_dir.display(),
                    self.project()
                        .map(|d| format!(" or {}", d.display()))
                        .unwrap_or_default()
                ));
            } else {
                msg.push_str(&format!(" (available: {})", names.join(", ")));
            }
            if !l.errors.is_empty() {
                msg.push_str(&format!(
                    "; {} team file(s) have errors, see `selachi-agent team list`",
                    l.errors.len()
                ));
            }
            return Err(msg);
        };
        resolve(team, &l.roles).map_err(|e| e.to_string())
    }
}

/// Find the roles a team names.
pub fn resolve(team: &Team, roles: &[Role]) -> Result<ResolvedTeam, TeamError> {
    let mut problems = Vec::new();
    let find = |n: &str| roles.iter().find(|r| same(&r.name, n)).cloned();
    let mut found: Vec<Role> = Vec::new();
    for n in &team.roles {
        match find(n) {
            Some(r) => found.push(r),
            None => problems.push(format!(
                "the role {n:?} does not exist (roles: {})",
                if roles.is_empty() {
                    "none".to_string()
                } else {
                    roles
                        .iter()
                        .map(|r| r.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            )),
        }
    }
    let synthesizer = match team.synthesizer.as_deref() {
        None => None,
        Some(s) => {
            let r = find(s);
            if r.is_none() {
                problems.push(format!("the synthesizer role {s:?} does not exist"));
            }
            r
        }
    };
    if !problems.is_empty() {
        return Err(TeamError {
            path: team.path.clone(),
            problems: problems
                .into_iter()
                .map(|p| format!("team {:?}: {p}", team.name))
                .collect(),
        });
    }
    // the synthesizer works at the end, not in the fan-out
    if let Some(s) = &synthesizer {
        found.retain(|r| !same(&r.name, &s.name));
    }
    if found.is_empty() {
        return Err(TeamError::one(
            &team.path,
            format!("team {:?} has no role besides the synthesizer", team.name),
        ));
    }
    Ok(ResolvedTeam {
        team: team.clone(),
        roles: found,
        synthesizer,
    })
}

/// File name for a role or team name.
pub fn slugify(name: &str) -> String {
    crate::profiles::slugify(name)
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

fn s(v: &str) -> String {
    toml::Value::String(v.to_string()).to_string()
}

fn list(items: &[String]) -> String {
    format!(
        "[{}]",
        items.iter().map(|i| s(i)).collect::<Vec<_>>().join(", ")
    )
}

fn multiline(key: &str, text: &str, out: &mut String) {
    let t = text.trim_end();
    if t.is_empty() {
        return;
    }
    let literal_ok = !t.contains("'''")
        && !t.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
        && !t.ends_with('\'')
        && t.contains('\n');
    if literal_ok {
        out.push_str(&format!("{key} = '''\n{}\n'''\n", t.replace("\r\n", "\n")));
    } else {
        out.push_str(&format!("{key} = {}\n", s(t)));
    }
}

fn header_lines(header: Option<&str>, out: &mut String) {
    if let Some(h) = header {
        for line in h.lines() {
            out.push_str("# ");
            out.push_str(line);
            out.push('\n');
        }
    }
}

/// TOML text of a role file. Round-trips through [`RoleFile::parse`].
pub fn emit_role_toml(r: &RoleFile, header: Option<&str>) -> String {
    let mut out = String::new();
    header_lines(header, &mut out);
    out.push_str(&format!("name = {}\n", s(&r.name)));
    if !r.role.trim().is_empty() {
        out.push_str(&format!("role = {}\n", s(&r.role)));
    }
    out.push_str(&format!("description = {}\n", s(&r.description)));
    if let Some(p) = &r.profile {
        out.push_str(&format!("profile = {}\n", s(p)));
    }
    if let Some(a) = &r.agent {
        out.push_str(&format!("agent = {}\n", s(a)));
    }
    if let Some(m) = &r.model {
        out.push_str(&format!("model = {}\n", s(m)));
    }
    if let Some(e) = &r.effort {
        out.push_str(&format!("effort = {}\n", s(e)));
    }
    if let Some(p) = &r.permission {
        out.push_str(&format!("permission = {}\n", s(p)));
    }
    if let Some(w) = r.worktree {
        out.push_str(&format!("worktree = {w}\n"));
    }
    match &r.timeout {
        Some(TimeoutValue::Secs(n)) => out.push_str(&format!("timeout = {n}\n")),
        Some(TimeoutValue::Text(t)) => out.push_str(&format!("timeout = {}\n", s(t))),
        None => {}
    }
    if let Some(b) = r.budget_tokens {
        out.push_str(&format!("budget_tokens = {b}\n"));
    }
    if let Some(a) = &r.approvals {
        out.push_str(&format!("approvals = {}\n", s(a)));
    }
    if !r.allowed_commands.is_empty() {
        out.push_str(&format!(
            "allowed_commands = {}\n",
            list(&r.allowed_commands)
        ));
    }
    if !r.when.is_empty() {
        out.push_str(&format!("when = {}\n", list(&r.when)));
    }
    multiline("focus", &r.focus, &mut out);
    multiline("output", &r.output, &mut out);
    out
}

/// TOML text of a team file. Round-trips through [`TeamFile::parse`].
pub fn emit_team_toml(t: &TeamFile, header: Option<&str>) -> String {
    let mut out = String::new();
    header_lines(header, &mut out);
    out.push_str(&format!("name = {}\n", s(&t.name)));
    out.push_str(&format!("description = {}\n", s(&t.description)));
    let mode = if t.mode.trim().is_empty() {
        "broadcast"
    } else {
        t.mode.trim()
    };
    out.push_str(&format!("mode = {}\n", s(mode)));
    out.push_str(&format!("roles = {}\n", list(&t.roles)));
    if let Some(e) = &t.executor {
        out.push_str(&format!("executor = {}\n", s(e)));
    }
    if let Some(e) = &t.synthesizer {
        out.push_str(&format!("synthesizer = {}\n", s(e)));
    }
    if let Some(n) = t.max_concurrent {
        out.push_str(&format!("max_concurrent = {n}\n"));
    }
    if let Some(b) = t.budget_tokens {
        out.push_str(&format!("budget_tokens = {b}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(text: &str) -> Result<Role, TeamError> {
        Role::from_toml(text, Path::new("C:/x/tester.toml"), Scope::Global)
    }

    fn team(text: &str) -> Result<Team, TeamError> {
        Team::from_toml(text, Path::new("C:/x/t.toml"), Scope::Global)
    }

    #[test]
    fn a_full_role_parses() {
        let r = role(
            r#"
name = "tester"
role = "Tester"
description = "tests"
focus = "Find untested paths."
output = "findings"
when = ["**/*.rs", "tests/**"]
profile = "Tests"
agent = "Claude"
model = "sonnet"
effort = "HIGH"
permission = "accept_edits"
worktree = true
timeout = "20m"
budget_tokens = 1000
approvals = "allowlist"
allowed_commands = ["cargo   test *"]
"#,
        )
        .unwrap();
        assert_eq!((r.name.as_str(), r.label.as_str()), ("tester", "Tester"));
        assert_eq!(r.permission, Some(Permission::AcceptEdits));
        assert_eq!(r.effort.as_deref(), Some("high"));
        assert_eq!(r.timeout, Some(Duration::from_secs(1200)));
        assert_eq!(r.allowed_commands, ["cargo test *"]);
        assert_eq!(r.approvals, Some(ApprovalMode::Allowlist));
        // minimal: label defaults to the name
        let m = role("name=\"a\"\nfocus=\"x\"\nagent=\"codex\"\n").unwrap();
        assert_eq!(m.label, "a");
        assert!(m.permission.is_none() && m.when.is_empty());
    }

    #[test]
    fn role_validation_collects_clear_errors() {
        let e = role("description=\"x\"\n").unwrap_err();
        let all = e.problems.join("\n");
        for needle in [
            "`name` is required",
            "`focus` is required",
            "needs a `profile`",
        ] {
            assert!(all.contains(needle), "{needle} in {all}");
        }
        let e = role(
            "name=\"a\"\nfocus=\"f\"\nagent=\"gpt\"\npermission=\"full\"\neffort=\"x\"\ntimeout=\"soon\"\nbudget_tokens=0\napprovals=\"yolo\"\nwhen=[\"../x\", \"\"]\nallowed_commands=[\"a; b\"]\n",
        )
        .unwrap_err();
        let all = e.problems.join("\n");
        for needle in [
            "`agent` = \"gpt\"",
            "never delegable",
            "`effort`",
            "`timeout`",
            "`budget_tokens`",
            "ask, allowlist or auto",
            "when[0]",
            "when[1]",
            "allowed_commands[0]",
        ] {
            assert!(all.contains(needle), "{needle} missing in {all}");
        }
        // an unknown key (a typo) is an error, not a dropped restriction
        let e = role("name=\"a\"\nfocus=\"f\"\nagent=\"codex\"\npermision=\"read-only\"\n")
            .unwrap_err();
        assert!(e.to_string().contains("permision"), "{e}");
        assert!(role("name = ")
            .unwrap_err()
            .to_string()
            .contains("not a valid role"));
        // a profile alone is enough
        assert!(role("name=\"a\"\nfocus=\"f\"\nprofile=\"Tests\"\n").is_ok());
    }

    #[test]
    fn team_validation() {
        let t = team("name=\"T\"\nroles=[\"a\",\"b\"]\n").unwrap();
        assert_eq!((t.mode, t.max_concurrent), (Mode::Broadcast, 3));
        assert_eq!(
            team("name=\"T\"\nmode=\"Revisión\"\nroles=[\"a\",\"b\"]\nexecutor=\"a\"\n")
                .unwrap()
                .mode,
            Mode::Review
        );
        let bad = |txt: &str| team(txt).unwrap_err().problems.join("\n");
        assert!(bad("name=\"T\"\nroles=[]\n").contains("`roles` is empty"));
        assert!(bad("name=\"T\"\nroles=[\"a\",\"A\"]\n").contains("listed twice"));
        assert!(bad("name=\"T\"\nmode=\"review\"\nroles=[\"a\",\"b\"]\n")
            .contains("needs an `executor`"));
        assert!(
            bad("name=\"T\"\nmode=\"review\"\nroles=[\"a\",\"b\"]\nexecutor=\"z\"\n")
                .contains("not one of")
        );
        assert!(
            bad("name=\"T\"\nmode=\"broadcast\"\nroles=[\"a\"]\nexecutor=\"a\"\n")
                .contains("only makes sense")
        );
        assert!(bad("name=\"T\"\nmode=\"x\"\nroles=[\"a\"]\n")
            .contains("broadcast, review or synthesis"));
        assert!(
            bad("name=\"T\"\nroles=[\"a\"]\nmax_concurrent=0\nbudget_tokens=0\n")
                .contains("at least 1")
        );
        assert!(bad("name=\"T\"\nroles=[\"a\"]\nmax_concurrent=99\n").contains("at most 8"));
        assert!(bad("name=\"T\"\nroles=[\"a\"]\nrole=\"x\"\n").contains("role"));
    }

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), text).unwrap();
    }

    #[test]
    fn library_scans_both_folders_and_resolves() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let proj = tmp.path().join("proj");
        let g = store::paths::teams_dir_in(&data);
        let p = store::paths::project_teams_dir(&proj);
        let role_text =
            |n: &str, agent: &str| format!("name=\"{n}\"\nfocus=\"f\"\nagent=\"{agent}\"\n");
        write(&roles_dir(&g), "tester.toml", &role_text("tester", "codex"));
        write(&roles_dir(&g), "sec.toml", &role_text("sec", "codex"));
        write(&roles_dir(&p), "mine.toml", &role_text("TESTER", "claude"));
        write(&roles_dir(&g), "broken.toml", "name=\"x\"\n");
        write(
            &g,
            "all.toml",
            "name=\"All\"\nroles=[\"tester\",\"sec\"]\nsynthesizer=\"sec\"\n",
        );
        write(&g, "ghost.toml", "name=\"Ghost\"\nroles=[\"nobody\"]\n");
        write(&p, "all2.toml", "name=\"all\"\nroles=[\"tester\"]\n");
        write(&g, "notes.txt", "ignored");
        let lib = TeamLibrary::new(&data, Some(&proj), true);
        let l = lib.list();
        assert_eq!(l.roles.len(), 2, "{:?}", l.roles);
        assert_eq!(l.teams.len(), 2);
        // the project role replaced the global one
        let t = l
            .roles
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case("tester"))
            .unwrap();
        assert_eq!(
            (t.scope, t.shadows_global, t.agent.as_deref()),
            (Scope::Project, true, Some("claude"))
        );
        // broken role file + ghost team
        assert!(l
            .errors
            .iter()
            .any(|e| e.to_string().contains("broken.toml")));
        assert!(l
            .errors
            .iter()
            .any(|e| e.to_string().contains("\"nobody\" does not exist")));
        let all = lib.find("ALL").unwrap();
        assert_eq!(all.team.scope, Scope::Project);
        assert_eq!(all.roles.len(), 1);
        // the global version of "All" has a synthesizer that leaves the fan-out
        let off = TeamLibrary::new(&data, Some(&proj), false);
        let all = off.find("all").unwrap();
        assert_eq!(all.synthesizer.as_ref().unwrap().name, "sec");
        assert_eq!(
            all.roles
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            ["tester"]
        );
        let e = lib.find("nope").unwrap_err();
        assert!(
            e.contains("available: ") && e.contains("team file(s) have errors"),
            "{e}"
        );
        assert!(lib.find("ghost").unwrap_err().contains("nobody"));
        // a duplicate name in one folder is reported
        write(&g, "all3.toml", "name=\"ALL\"\nroles=[\"tester\"]\n");
        assert!(TeamLibrary::new(&data, None, true)
            .list()
            .errors
            .iter()
            .any(|e| e.to_string().contains("already used")));
    }

    #[test]
    fn emit_round_trips() {
        let r = RoleFile {
            name: "q\"uote".into(),
            role: "Quote".into(),
            description: "d".into(),
            focus: "line one\nline two".into(),
            output: "one line".into(),
            when: vec!["**/*.rs".into()],
            agent: Some("codex".into()),
            timeout: Some(TimeoutValue::Text("5m".into())),
            allowed_commands: vec!["cargo *".into()],
            approvals: Some("allowlist".into()),
            ..RoleFile::default()
        };
        let text = emit_role_toml(&r, Some("hi"));
        let back = RoleFile::parse(&text).unwrap();
        assert_eq!(back.name, r.name);
        assert_eq!(back.focus.trim_end(), r.focus);
        assert_eq!(back.when, r.when);
        assert_eq!(back.allowed_commands, r.allowed_commands);
        assert!(back.validate(Path::new("x.toml"), Scope::Global).is_ok());
        let t = TeamFile {
            name: "T".into(),
            mode: "review".into(),
            roles: vec!["a".into(), "b".into()],
            executor: Some("a".into()),
            synthesizer: None,
            max_concurrent: Some(2),
            budget_tokens: Some(9),
            description: String::new(),
        };
        let back = TeamFile::parse(&emit_team_toml(&t, None)).unwrap();
        assert_eq!(back, t);
    }
}
