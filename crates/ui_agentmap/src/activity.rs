//! The pure part of the live activity feed of the inspector: what a run is doing, built from two
//! sources and merged by time. No gpui, no I/O: everything is unit-tested.
//!
//! * **Source A, `chat.db` / the chat runtime** ([`chat_events`]): the child thread's messages as
//!   `chat_core` folds them: assistant text, command rows, edit rows, approval rows.
//! * **Source B, the harness events log** ([`log_events`] over [`crate::events_log`]): streaming
//!   text, commands with exit code / duration / output tail, file edits with +/-, approvals with
//!   their decision and reason.
//! * [`build_feed`] merges them. Messages come from the chat when it has any (the log's deltas are
//!   the fallback, e.g. when the child runs in another process and the chat copy is behind);
//!   commands are joined by tool id (the log completes the chat row); files and approvals come from
//!   the log when it has any, else from the chat. Events are ordered by time and only the last
//!   [`MAX_EVENTS`] are kept. Every free text passes through `store::redact`.
//! * [`external_feed`]: a process launched outside the harness has no feed of its own; its child
//!   processes are shown as commands (redacted command line, duration, CPU / RAM).
//! * [`LiveTrack`] / [`live_line`]: the one-line state of a running node for the tree and graph
//!   rows (`ejecutando `cargo test`` / `escribiendo…` / `esperando aprobación`).


mod build;
mod live;
mod types;

pub use build::*;
pub use live::*;
pub use types::*;

#[cfg(test)]
mod tests;
