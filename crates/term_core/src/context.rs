//! The last finished (and last failed) command block of the process, shared across sessions.
//!
//! The chat's `@terminal` / `@error` mentions need "the output of the last finished command" and
//! "the last failed one" without reaching into the UI: every [`Session`](crate::Session) publishes
//! a bounded [`BlockSnapshot`] when a command finishes (see the block tracker), and any crate can
//! read the latest one here. Nothing runs when no command finishes; the store is a single mutex.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// A command block flattened to text: the command line, its (bounded) output and how it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockSnapshot {
    /// The command line, when the shell reported it.
    pub command: Option<String>,
    /// Plain output text (bounded when published).
    pub output: String,
    /// Exit code reported by the shell.
    pub exit_code: Option<i32>,
    /// Working directory when the command started.
    pub cwd: Option<PathBuf>,
    /// The command finished with a non-zero exit code.
    pub failed: bool,
}

impl BlockSnapshot {
    /// `true` when there is something worth showing (a command or some output).
    pub fn is_empty(&self) -> bool {
        self.command
            .as_deref()
            .is_none_or(|c| c.trim().is_empty())
            && self.output.trim().is_empty()
    }
}

#[derive(Default)]
struct Store {
    finished: Option<BlockSnapshot>,
    failed: Option<BlockSnapshot>,
}

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();

fn store() -> &'static Mutex<Store> {
    STORE.get_or_init(|| Mutex::new(Store::default()))
}

/// The last command block that finished, whatever its exit code.
pub fn last_finished_block() -> Option<BlockSnapshot> {
    let guard = store().lock().unwrap_or_else(|e| e.into_inner());
    guard.finished.clone()
}

/// The last command block that finished with a non-zero exit code.
pub fn last_failed_block() -> Option<BlockSnapshot> {
    let guard = store().lock().unwrap_or_else(|e| e.into_inner());
    guard.failed.clone()
}

/// Records a finished block (called by the session when a command finishes; last writer wins).
pub(crate) fn publish(snapshot: BlockSnapshot) {
    if snapshot.is_empty() {
        return;
    }
    let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
    if snapshot.failed {
        guard.failed = Some(snapshot.clone());
    }
    guard.finished = Some(snapshot);
}

/// Tests: forget what was published so a test is not affected by commands run by another.
#[cfg(test)]
pub fn clear() {
    let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
    *guard = Store::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishing_keeps_the_last_finished_and_the_last_failed_apart() {
        clear();
        publish(BlockSnapshot {
            command: Some("cargo test".into()),
            output: "ok".into(),
            exit_code: Some(0),
            cwd: None,
            failed: false,
        });
        assert_eq!(
            last_finished_block().map(|b| b.command),
            Some(Some("cargo test".into()))
        );
        assert!(last_failed_block().is_none());

        publish(BlockSnapshot {
            command: Some("cargo build".into()),
            output: "error".into(),
            exit_code: Some(1),
            cwd: None,
            failed: true,
        });
        assert_eq!(
            last_failed_block().map(|b| b.command),
            Some(Some("cargo build".into()))
        );
        // A later success moves "finished" but keeps the last failure.
        publish(BlockSnapshot {
            command: Some("cargo run".into()),
            output: "hi".into(),
            exit_code: Some(0),
            cwd: None,
            failed: false,
        });
        assert_eq!(
            last_finished_block().map(|b| b.command),
            Some(Some("cargo run".into()))
        );
        assert_eq!(
            last_failed_block().map(|b| b.command),
            Some(Some("cargo build".into()))
        );
        clear();
    }

    #[test]
    fn empty_snapshots_are_ignored() {
        clear();
        publish(BlockSnapshot {
            command: None,
            output: "  ".into(),
            exit_code: None,
            cwd: None,
            failed: false,
        });
        assert!(last_finished_block().is_none());
        clear();
    }
}
