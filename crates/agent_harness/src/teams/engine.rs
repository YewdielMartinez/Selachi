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

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::mcp::runs::Spec;
use crate::mcp::CallState;
use crate::output::{RunResult, RunStatus};
use crate::policy::Permission;
use crate::registry::Registry;

use super::record::{Phase, RoleEntry, RoleState};
use super::{Mode, ResolvedTeam, Role};

mod driver;
mod process;
mod spec;

pub use driver::run_team;
pub use process::ProcessRunner;
pub use spec::{
    allocate_budget, dry_specs, is_editing, review_extra, role_permission, role_prompt, role_spec,
    spec_to_request, synthesis_prompt,
};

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

#[cfg(test)]
mod tests;
