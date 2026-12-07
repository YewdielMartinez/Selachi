//! Plans (batch 4): a deterministic graph of tasks, each one run by an existing agent profile.
//!
//! A plan is a TOML file at `<project>/.selachi/plans/*.toml` (or the same object as JSON over MCP):
//! a name, a goal, an optional token budget and a list of `[[task]]`s with their profile, goal,
//! acceptance criteria and dependencies. [`PlanFile`] is the on-disk shape; [`Plan`] is the validated
//! one, with its tasks in dependency order.
//!
//! This module owns only the format and its validation. [`engine`] executes a validated plan,
//! [`record`] keeps the `agent-runs/plans/<id>.json` record the app and the MCP tools read, and
//! [`checks`] runs the scope check and the shell checks. [`cli`] is the `selachi-agent plan ...`
//! command.
//!
//! Validation rules (every error is a sentence that says what to change, like [`crate::teams::TeamError`]):
//!
//! * at most [`MAX_TASKS`] tasks, ids `[a-z0-9-]`, unique;
//! * `depends` names existing task ids, no cycles (the error names the cycle, e.g. `a -> b -> a`);
//! * `profile` names a profile that exists (checked with the caller's own library, so a plan can only
//!   use what the person could run by hand);
//! * `scope` entries are project-relative globs;
//! * `checks` entries are non-empty shell commands, at most [`MAX_CHECKS`], [`MAX_CHECK_CHARS`] each;
//! * `max_retries` is 0..=3 (default 1), `max_concurrent` at least 1 (the engine clamps it to
//!   `[delegation] max_concurrent`), `start` is `manual` or `auto`.

pub mod checks;
pub mod cli;
pub mod engine;
pub mod record;

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::policy::Permission;

/// Most tasks of one plan.
pub const MAX_TASKS: usize = 30;
/// Most acceptance criteria of one task.
pub const MAX_ACCEPT: usize = 50;
/// Most dependencies of one task.
pub const MAX_DEPENDS: usize = MAX_TASKS;
/// Most checks of a plan or a task.
pub const MAX_CHECKS: usize = 20;
/// Longest check command, in characters.
pub const MAX_CHECK_CHARS: usize = 500;
/// Longest plan name, in characters.
pub const MAX_NAME_CHARS: usize = 200;
/// Longest task id, in characters.
pub const MAX_ID_CHARS: usize = 64;
/// Longest goal (plan or task), in characters.
pub const MAX_GOAL_CHARS: usize = 4_000;
/// Longest acceptance criterion, in characters.
pub const MAX_ACCEPT_CHARS: usize = 500;
/// Default number of retries of a task whose verification fails.
pub const DEFAULT_MAX_RETRIES: u32 = 1;
/// Highest accepted `max_retries`.
pub const MAX_RETRIES: u32 = 3;

fn default_start() -> String {
    "manual".to_string()
}

fn is_manual_start(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "manual" | "auto")
}

/// The file as it is on disk (strings still unvalidated). Unknown keys are an error.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlanFile {
    pub name: String,
    pub goal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    pub checks: Vec<String>,
    #[serde(default = "default_start")]
    pub start: String,
    /// `[[task]]` in TOML / `"task": [...]` in JSON.
    #[serde(default)]
    pub task: Vec<TaskFile>,
}

/// One task of a plan file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskFile {
    pub id: String,
    pub profile: String,
    pub goal: String,
    pub accept: Vec<String>,
    pub depends: Vec<String>,
    pub scope: Vec<String>,
    pub checks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<u64>,
}

/// A validated task.
#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub id: String,
    pub profile: String,
    pub goal: String,
    pub accept: Vec<String>,
    pub depends: Vec<String>,
    /// Empty = the profile's `write_scope`.
    pub scope: Vec<String>,
    /// Added to the profile's `checks`.
    pub checks: Vec<String>,
    pub budget_tokens: Option<u64>,
}

/// A validated plan. `tasks` keeps the declaration order (what the record shows); `order` is a
/// topological order of indices into it (what the engine schedules by).
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub name: String,
    pub goal: String,
    pub budget_tokens: Option<u64>,
    pub max_concurrent: Option<usize>,
    pub max_retries: u32,
    pub checks: Vec<String>,
    pub auto_start: bool,
    pub tasks: Vec<Task>,
    pub order: Vec<usize>,
}

impl Plan {
    pub fn task(&self, id: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.tasks.iter().position(|t| t.id == id)
    }
}

/// What the engine needs to know about a profile before running it.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileView {
    pub agent: String,
    pub model: Option<String>,
    pub permission: Permission,
    /// Informative only: a task never gets a worktree of its own; the child run sees it is inside
    /// the plan's worktree (`selachi/plan-<id>`) and uses it (see `run::in_plan_worktree`).
    pub worktree: bool,
    pub write_scope: Vec<String>,
    pub checks: Vec<String>,
    pub memory: bool,
}

impl ProfileView {
    /// A task with this profile may write (and therefore runs alone, one at a time).
    pub fn writes(&self) -> bool {
        self.permission >= Permission::Ask
    }
}

/// Why a plan file is not usable: every problem found, each a sentence.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanError {
    pub path: PathBuf,
    pub problems: Vec<String>,
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.problems.join("; "))
    }
}

impl std::error::Error for PlanError {}

impl PlanError {
    pub fn one(path: &Path, problem: impl Into<String>) -> PlanError {
        PlanError {
            path: path.to_path_buf(),
            problems: vec![problem.into()],
        }
    }
}

fn has_control(s: &str) -> bool {
    s.chars().any(|c| c.is_control())
}

fn parse_toml(text: &str, path: &Path) -> Result<PlanFile, PlanError> {
    toml::from_str(text).map_err(|e| {
        let msg = e.message().to_string();
        match e.span() {
            Some(span) => {
                let line = text[..span.start.min(text.len())].matches('\n').count() + 1;
                PlanError::one(path, format!("line {line}: {msg}"))
            }
            None => PlanError::one(path, msg),
        }
    })
}

/// A plan id: used as the worktree name and as a file name, so it can only be `[a-z0-9-]`.
pub fn valid_task_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= MAX_ID_CHARS
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}

impl PlanFile {
    /// Parse TOML. `path` is only used for the error message.
    pub fn parse_toml(text: &str, path: &Path) -> Result<PlanFile, PlanError> {
        parse_toml(text, path)
    }

    /// Parse the JSON form (`{"name":…, "task":[…]}`), as sent by MCP.
    pub fn parse_json(text: &str, path: &Path) -> Result<PlanFile, PlanError> {
        serde_json::from_str(text).map_err(|e| PlanError::one(path, format!("bad JSON: {e}")))
    }

    /// Parse a file by extension (`.json` = JSON, anything else = TOML).
    pub fn parse_file(path: &Path) -> Result<PlanFile, PlanError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| PlanError::one(path, format!("cannot read the plan file: {e}")))?;
        if path
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("json"))
        {
            PlanFile::parse_json(&text, path)
        } else {
            PlanFile::parse_toml(&text, path)
        }
    }

    /// Validate every field. `profile_ok` says whether a profile name exists for this project (the
    /// caller decides; tests pass `|_| true`). Returns the plan with a topological order.
    pub fn validate(
        &self,
        path: &Path,
        profile_ok: &dyn Fn(&str) -> bool,
    ) -> Result<Plan, PlanError> {
        let mut problems: Vec<String> = Vec::new();

        let name = self.name.trim();
        if name.is_empty() {
            problems.push("`name` is required".into());
        } else if name.chars().count() > MAX_NAME_CHARS || has_control(name) {
            problems.push(format!(
                "`name` must be 1-{MAX_NAME_CHARS} characters, without line breaks"
            ));
        }

        let goal = self.goal.trim();
        if goal.is_empty() {
            problems.push("`goal` is required (the plan's overall objective)".into());
        } else if goal.chars().count() > MAX_GOAL_CHARS {
            problems.push(format!("`goal` is longer than {MAX_GOAL_CHARS} characters"));
        }

        if matches!(self.budget_tokens, Some(0)) {
            problems.push("`budget_tokens` must be at least 1 (or omitted)".into());
        }
        if let Some(c) = self.max_concurrent {
            if c == 0 {
                problems.push("`max_concurrent` must be at least 1 (or omitted)".into());
            }
        }
        if let Some(r) = self.max_retries {
            if r > MAX_RETRIES {
                problems.push(format!(
                    "`max_retries` must be between 0 and {MAX_RETRIES} (default {DEFAULT_MAX_RETRIES})"
                ));
            }
        }
        if !is_manual_start(&self.start) {
            problems.push(format!(
                "`start` = {:?} must be `manual` (default) or `auto`",
                self.start
            ));
        }
        validate_checks("checks", &self.checks, &mut problems);

        if self.task.is_empty() {
            problems.push("the plan has no tasks (`[[task]]`)".into());
        } else if self.task.len() > MAX_TASKS {
            problems.push(format!("the plan has more than {MAX_TASKS} tasks"));
        }

        // ids, duplicate ids
        let mut id_index: HashMap<String, usize> = HashMap::new();
        for (i, t) in self.task.iter().enumerate() {
            let id = t.id.trim();
            if id.is_empty() {
                problems.push(format!("task[{}] has no `id`", i + 1));
                continue;
            }
            if !valid_task_id(id) {
                problems.push(format!(
                    "the task id {id:?} must be [a-z0-9-] (no spaces, no uppercase), at most {MAX_ID_CHARS} characters"
                ));
            }
            if let Some(first) = id_index.insert(id.to_string(), i) {
                problems.push(format!(
                    "the task id {id:?} is repeated (tasks {} and {})",
                    first + 1,
                    i + 1
                ));
            }
        }

        // per-task fields and dependencies
        for (i, t) in self.task.iter().enumerate() {
            let label = if t.id.trim().is_empty() {
                format!("task[{}]", i + 1)
            } else {
                format!("task {:?}", t.id.trim())
            };
            let profile = t.profile.trim();
            if profile.is_empty() {
                problems.push(format!("{label} has no `profile`"));
            } else if profile.starts_with('-')
                || has_control(profile)
                || profile.chars().count() > 64
            {
                problems.push(format!(
                    "{label} has an unusable `profile` {profile:?} (a name, 1-64 characters)"
                ));
            } else if !profile_ok(profile) {
                problems.push(format!(
                    "{label} uses the profile {profile:?}, which does not exist (see `selachi-agent profiles list`)"
                ));
            }
            if t.goal.trim().is_empty() {
                problems.push(format!("{label} has no `goal`"));
            } else if t.goal.trim().chars().count() > MAX_GOAL_CHARS {
                problems.push(format!(
                    "{label}: `goal` is longer than {MAX_GOAL_CHARS} characters"
                ));
            }
            if t.accept.len() > MAX_ACCEPT {
                problems.push(format!(
                    "{label} has more than {MAX_ACCEPT} acceptance criteria"
                ));
            }
            for (j, a) in t.accept.iter().enumerate() {
                if a.trim().is_empty() || a.chars().count() > MAX_ACCEPT_CHARS {
                    problems.push(format!(
                        "{label}: accept[{j}] must be 1-{MAX_ACCEPT_CHARS} characters"
                    ));
                }
            }
            if t.depends.len() > MAX_DEPENDS {
                problems.push(format!("{label} has more than {MAX_DEPENDS} dependencies"));
            }
            for d in &t.depends {
                let d = d.trim();
                if d.is_empty() || !id_index.contains_key(d) {
                    problems.push(format!(
                        "{label} depends on {d:?}, which is not a task of this plan"
                    ));
                } else if d == t.id.trim() {
                    problems.push(format!("{label} depends on itself"));
                }
            }
            for (j, g) in t.scope.iter().enumerate() {
                if let Some(why) = crate::teams::glob::pattern_problem(g) {
                    problems.push(format!("{label}: scope[{j}] {why}"));
                }
            }
            validate_checks(&format!("{label}: checks"), &t.checks, &mut problems);
            if matches!(t.budget_tokens, Some(0)) {
                problems.push(format!(
                    "{label}: `budget_tokens` must be at least 1 (or omitted)"
                ));
            }
        }

        if !problems.is_empty() {
            return Err(PlanError {
                path: path.to_path_buf(),
                problems,
            });
        }

        let order = topo_order(&self.task, &id_index).map_err(|cycle| {
            PlanError::one(path, format!("the tasks have a dependency cycle: {cycle}"))
        })?;

        Ok(Plan {
            name: name.to_string(),
            goal: goal.to_string(),
            budget_tokens: self.budget_tokens,
            max_concurrent: self.max_concurrent,
            max_retries: self.max_retries.unwrap_or(DEFAULT_MAX_RETRIES),
            checks: self.checks.iter().map(|c| c.trim().to_string()).collect(),
            auto_start: self.start.trim().eq_ignore_ascii_case("auto"),
            tasks: self
                .task
                .iter()
                .map(|t| Task {
                    id: t.id.trim().to_string(),
                    profile: t.profile.trim().to_string(),
                    goal: t.goal.trim().to_string(),
                    accept: t.accept.iter().map(|a| a.trim().to_string()).collect(),
                    depends: t.depends.iter().map(|d| d.trim().to_string()).collect(),
                    scope: t.scope.iter().map(|g| g.trim().to_string()).collect(),
                    checks: t.checks.iter().map(|c| c.trim().to_string()).collect(),
                    budget_tokens: t.budget_tokens,
                })
                .collect(),
            order,
        })
    }
}

fn validate_checks(what: &str, checks: &[String], problems: &mut Vec<String>) {
    if checks.len() > MAX_CHECKS {
        problems.push(format!("{what} has more than {MAX_CHECKS} entries"));
    }
    for (i, c) in checks.iter().enumerate() {
        let t = c.trim();
        if t.is_empty() {
            problems.push(format!("{what}[{i}] is empty"));
        } else if t.chars().count() > MAX_CHECK_CHARS {
            problems.push(format!(
                "{what}[{i}] is longer than {MAX_CHECK_CHARS} characters"
            ));
        } else if t.chars().any(|c| c == '\n' || c == '\r') {
            problems.push(format!("{what}[{i}] must be a single line"));
        }
    }
}

/// Depth-first topological sort; a cycle is reported with its task ids (`a -> b -> a`).
fn topo_order(tasks: &[TaskFile], id_index: &HashMap<String, usize>) -> Result<Vec<usize>, String> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Visiting,
        Done,
    }
    fn visit(
        i: usize,
        tasks: &[TaskFile],
        id_index: &HashMap<String, usize>,
        marks: &mut [Mark],
        stack: &mut Vec<usize>,
        out: &mut Vec<usize>,
    ) -> Result<(), String> {
        match marks[i] {
            Mark::Done => return Ok(()),
            Mark::Visiting => {
                let start = stack.iter().position(|&x| x == i).unwrap_or(0);
                let mut names: Vec<String> = stack[start..]
                    .iter()
                    .map(|&x| tasks[x].id.trim().to_string())
                    .collect();
                names.push(tasks[i].id.trim().to_string());
                return Err(names.join(" -> "));
            }
            Mark::New => {}
        }
        marks[i] = Mark::Visiting;
        stack.push(i);
        for d in &tasks[i].depends {
            let d = d.trim();
            if let Some(&j) = id_index.get(d) {
                visit(j, tasks, id_index, marks, stack, out)?;
            }
        }
        stack.pop();
        marks[i] = Mark::Done;
        out.push(i);
        Ok(())
    }

    let mut marks = vec![Mark::New; tasks.len()];
    let mut order = Vec::with_capacity(tasks.len());
    for i in 0..tasks.len() {
        if tasks[i].id.trim().is_empty() {
            continue;
        }
        let mut stack = Vec::new();
        visit(i, tasks, id_index, &mut marks, &mut stack, &mut order)?;
    }
    Ok(order)
}

/// Where a plan file usually lives: `<project>/.selachi/plans`.
pub fn plans_dir_in(project: &Path) -> PathBuf {
    project.join(".selachi").join("plans")
}

/// The project a plan file belongs to: the folder above `<project>/.selachi/plans`. Falls back to
/// `fallback` when the file is not in that layout.
pub fn project_of_plan_file(path: &Path, fallback: Option<&Path>) -> PathBuf {
    let parent = path.parent();
    if let Some(plans) = parent {
        if plans.file_name().is_some_and(|n| n == "plans") {
            if let Some(selachi) = plans.parent() {
                if selachi.file_name().is_some_and(|n| n == ".selachi") {
                    if let Some(project) = selachi.parent() {
                        return project.to_path_buf();
                    }
                }
            }
        }
    }
    fallback
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(text: &str) -> Result<Plan, PlanError> {
        PlanFile::parse_toml(text, Path::new("plan.toml"))
            .and_then(|f| f.validate(Path::new("plan.toml"), &|_| true))
    }

    fn base(tasks: &str) -> String {
        format!("name=\"Plan\"\ngoal=\"hacer algo\"\n{tasks}")
    }

    #[test]
    fn valid_plan_is_ordered_by_dependencies() {
        let p = validate(&base(
            r#"
[[task]]
id = "api"
profile = "Backend"
goal = "crea el endpoint"
depends = ["diseno"]

[[task]]
id = "diseno"
profile = "Arquitecto"
goal = "diseña la interfaz"

[[task]]
id = "tests"
profile = "Tester"
goal = "prueba"
depends = ["api"]
"#,
        ))
        .unwrap();
        assert_eq!(p.tasks.len(), 3);
        let ids: Vec<&str> = p.order.iter().map(|&i| p.tasks[i].id.as_str()).collect();
        assert_eq!(ids, ["diseno", "api", "tests"]);
        assert!(!p.auto_start);
        assert_eq!(p.max_retries, 1);
    }

    #[test]
    fn cycles_name_the_cycle() {
        let e = validate(&base(
            r#"
[[task]]
id = "a"
profile = "P"
goal = "x"
depends = ["b"]

[[task]]
id = "b"
profile = "P"
goal = "y"
depends = ["a"]
"#,
        ))
        .unwrap_err();
        let all = e.problems.join("; ");
        assert!(
            all.contains("cycle") && all.contains("a -> b -> a"),
            "{all}"
        );
    }

    #[test]
    fn duplicate_ids_and_missing_dependencies_are_sentences() {
        let e = validate(&base(
            r#"
[[task]]
id = "a"
profile = "P"
goal = "x"
depends = ["nope"]

[[task]]
id = "a"
profile = "P"
goal = "y"
"#,
        ))
        .unwrap_err();
        let all = e.problems.join("; ");
        assert!(all.contains("repeated"), "{all}");
        assert!(all.contains("depends on \"nope\""), "{all}");
    }

    #[test]
    fn missing_profile_is_reported_by_the_caller() {
        let f = PlanFile::parse_toml(
            &base("[[task]]\nid=\"a\"\nprofile=\"Fantasma\"\ngoal=\"x\"\n"),
            Path::new("p.toml"),
        )
        .unwrap();
        let e = f
            .validate(Path::new("p.toml"), &|n| n != "Fantasma")
            .unwrap_err();
        assert!(e.problems.join("; ").contains("does not exist"), "{e}");
    }

    #[test]
    fn thresholds_and_unknown_keys() {
        let bad = PlanFile::parse_toml("name=\"x\"\ngoal=\"y\"\nbogus=1\n", Path::new("p.toml"));
        assert!(bad.is_err());
        let e = validate(&base(
            "budget_tokens = 0\nmax_retries = 9\nstart = \"whenever\"\nchecks = [\"\"]\n[[task]]\nid=\"A\"\nprofile=\"P\"\ngoal=\"\"\n",
        ))
        .unwrap_err();
        let all = e.problems.join("; ");
        for needle in [
            "budget_tokens",
            "max_retries",
            "start",
            "checks[0]",
            "[a-z0-9-]",
            "`goal`",
        ] {
            assert!(all.contains(needle), "missing {needle} in {all}");
        }
    }

    #[test]
    fn json_form_and_project_detection() {
        let f = PlanFile::parse_json(
            r#"{"name":"P","goal":"g","task":[{"id":"a","profile":"P","goal":"x"}]}"#,
            Path::new("p.json"),
        )
        .unwrap();
        assert_eq!(f.task.len(), 1);
        let proj = project_of_plan_file(
            Path::new("C:/repo/.selachi/plans/login.toml"),
            Some(Path::new("C:/other")),
        );
        assert_eq!(proj, PathBuf::from("C:/repo"));
        assert_eq!(
            project_of_plan_file(Path::new("C:/tmp/x.toml"), Some(Path::new("C:/other"))),
            PathBuf::from("C:/other")
        );
    }
}
