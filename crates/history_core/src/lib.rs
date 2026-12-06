//! `history_core`: Selachi's searchable command history (docs/ECOSISTEMA.md 5.7) and the
//! "Explicar error" prompt (5.8).
//!
//! * [`db`]: one SQLite file of its own (`history.db`, next to `state.db`), written on a
//!   background thread so the UI never waits. Commands that look like secrets, start with a
//!   space or are empty are never stored.
//! * [`capture`]: turns a finished OSC 133 block into a history row.
//! * [`explain`]: command + trimmed output + cwd + branch + exit code, redacted with
//!   `secrets_core` before it leaves the machine.
//!
//! The database is deliberately separate from `store`'s `state.db`: this crate owns its schema,
//! migrations and retention (`50k` rows), so it cannot break — or block — the session store.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod capture;
pub mod db;
pub mod explain;

pub use capture::from_block;
pub use db::{
    DEFAULT_MAX_ROWS, HistoryDb, HistoryEntry, HistoryFilter, MAX_COMMAND_LEN, NewCommand,
    OriginFilter, looks_sensitive,
};
pub use explain::{ErrorContext, build_error_context};
