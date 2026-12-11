//! `ThreadState`: the in-memory, UI-facing model of one thread, folded from the
//! [`agents_driver::AgentEvent`] stream. Pure (no I/O, no threads): [`ThreadState::apply`] takes an event and
//! returns what changed plus the records to persist, so it is trivially testable.
//!
//! Shape of a conversation:
//!
//! * A **user message** per `send` (text, attachments, checkpoint taken before the turn).
//! * One **assistant message per turn**. It opens with the first assistant-side event and is
//!   finalized (and persisted) on `Status(Done | Error)` or `Exited`. Its `blocks` are in
//!   arrival order: streamed `Text` (deltas appended to the open block), collapsed `Thinking`,
//!   tool rows and inline approval rows.
//! * Consecutive Read / Search / List tool calls are folded into one [`ExploreGroup`]
//!   ("Explored · 1 list · 2 searches · 1 file"). Thinking blocks between the calls do not break
//!   a group (they stay where they are, the group keeps growing above them); text, commands,
//!   edits and approvals do.
//! * **System messages** record local events (agent switched, errors that were not agent output).

use std::collections::HashMap;
use std::sync::Arc;

use agents_driver::{AgentKind, RateWindow};
use agents_svc::PricingTable;

use crate::limit::LimitHit;
use crate::model::{ThreadId, ThreadStatus};

mod apply;
mod persist;
mod subagents;
mod thread;
mod types;

#[cfg(test)]
mod tests;

pub use persist::{message_write, touched_paths, truncate_input};
pub(crate) use persist::{message_from_row, redact_text, redacted_block, truncate_chars};
pub use subagents::*;
pub use types::*;

// ---------------------------------------------------------------------------
// ThreadState
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    Text,
    Thinking,
}

#[derive(Debug, Clone, Copy)]
struct ToolLoc {
    msg: usize,
    block: usize,
    /// Index inside an [`ExploreGroup`].
    run: Option<usize>,
}

/// The folded state of one thread. Read it through [`crate::ThreadRuntime::with_state`].
#[derive(Debug, Clone)]
pub struct ThreadState {
    pub thread_id: ThreadId,
    pub status: ThreadStatus,
    pub messages: Vec<Message>,
    pub plan: Option<Plan>,
    pub usage: UsageTotals,
    pub context: Option<ContextUsage>,
    /// Commands, MCP servers and modes the live agent reported.
    pub info: AgentInfo,
    /// Latest windows pushed by the CLI, merged by name.
    pub rate_limits: Vec<RateWindow>,
    pub session_id: Option<String>,
    /// Model reported by the agent (`SessionStarted`), else the thread's model.
    pub model: Option<String>,
    /// Message of the last `Status(Error)` (cleared when a new turn starts).
    pub error: Option<String>,
    /// The usage limit that ended the turn, or a window at 100 % the CLI reported. Cleared when a
    /// new turn starts or the agent changes. Set by [`ThreadState::note_limit`].
    pub limit: Option<LimitHit>,
    /// Requests the driver refused by itself during the current turn (the last
    /// [`MAX_POLICY_DENIALS`]); cleared when a new user turn starts.
    pub policy_denials: Vec<PolicyDenial>,
    /// How many were refused in the current turn (also the ones no longer in `policy_denials`).
    pub policy_denied_total: u32,
    /// Unusual stop reason of the current turn (`max_tokens`, `cancelled`...), if any.
    pub stop_reason: Option<String>,
    /// Bumped on every transition that changed something.
    pub revision: u64,
    /// `turn_count()` right after the last compaction Selachi sent (`None` = never).
    pub compacted_at_turn: Option<usize>,
    /// The user turned automatic compaction off for this thread (`thread_prefs`).
    pub auto_compact_off: bool,
    /// Messages the user sent while a turn was running, in delivery order.
    pub queue: Vec<QueuedMessage>,
    /// Automatic delivery stopped (the last turn failed or was interrupted). `resume_queue`
    /// clears it.
    pub queue_paused: bool,
    /// The next turn must seed a fresh agent session with the surviving history (after a
    /// rewind): the CLI session was dropped, so the agent would otherwise start empty.
    pub reseed_pending: bool,
    /// The Claude sub-agents (`Task` calls) of the thread, for the agent map. Memory only.
    pub subagents: SubAgents,

    agent: AgentKind,
    pricing: Arc<PricingTable>,
    policy: CostPolicy,
    tool_index: HashMap<String, ToolLoc>,
    open: Option<usize>,
    stream: Option<Stream>,
    claude_last_total: f64,
    context_window: Option<u64>,
    title_set: bool,
}
