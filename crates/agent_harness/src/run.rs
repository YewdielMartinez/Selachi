//! The engine: one delegated run from the policy checks to the JSON result.
//!
//! ```text
//! policy (permission, depth, agent) -> budgets (daily tokens, weekly usage) -> slot (max N runs)
//!   -> child thread in chat.db (parent_thread_id / depth / delegated_by) [+ git worktree]
//!   -> checkpoint -> agent in a Job Object -> wait (timeout, cancel, token budget, approvals)
//!   -> diff since the checkpoint + usage/cost -> RunResult (+ registry record)
//! ```

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{Local, TimeZone};

use crate::policy::Refusal;

mod approval;
mod budget;
mod builder;
mod turn;

pub use builder::{ContinueRequest, Harness, HarnessBuilder, RunRequest, StartedHook};

/// Longest summary kept in the result (characters).
pub const MAX_SUMMARY_CHARS: usize = 8000;
/// How often the wait loop wakes up on its own (cancel marker, timeout). Events wake it sooner.
const POLL: Duration = Duration::from_millis(250);

enum Stop {
    Refused(Refusal),
    Failed(String),
}

impl From<Refusal> for Stop {
    fn from(r: Refusal) -> Stop {
        Stop::Refused(r)
    }
}

/// Unix ms of the last local midnight before `now_ms`.
pub fn local_day_start_ms(now_ms: i64) -> i64 {
    let Some(now) = Local.timestamp_millis_opt(now_ms).single() else {
        return now_ms - now_ms.rem_euclid(86_400_000);
    };
    let midnight = now.date_naive().and_hms_opt(0, 0, 0);
    midnight
        .and_then(|m| Local.from_local_datetime(&m).earliest())
        .map(|d| d.timestamp_millis())
        .unwrap_or(now_ms - now_ms.rem_euclid(86_400_000))
}

fn ms_of(t: std::time::SystemTime) -> Option<i64> {
    t.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

/// Absolute, existing directory without the `\\?\` prefix.
pub(crate) fn normalize_dir(p: &Path) -> Option<PathBuf> {
    let c = std::fs::canonicalize(p).ok()?;
    let clean = PathBuf::from(store::paths::clean_display(&c.to_string_lossy()));
    clean.is_dir().then_some(clean)
}

fn thread_title(agent: &str, prompt: &str) -> String {
    let first = prompt
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let short: String = first.chars().take(48).collect();
    format!("{agent}: {short}")
}

fn redacted(text: &str) -> String {
    store::redact(text).text
}
