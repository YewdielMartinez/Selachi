use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use agents_driver::AgentKind;
use agents_svc::PricingTable;

use crate::compact::{CompactFacts, CompactSetting};
use crate::limit::{LimitHit, LimitWindow};
use crate::model::{
    ApprovalDecision, CostSource, Role, ThreadId, ThreadRecord, ThreadStatus,
};

use super::persist::{auto_title, redact_text};
use super::types::*;
use super::ThreadState;

impl ThreadState {
    pub fn new(
        thread_id: ThreadId,
        agent: AgentKind,
        model: Option<String>,
        pricing: Arc<PricingTable>,
        policy: CostPolicy,
    ) -> Self {
        Self {
            thread_id,
            status: ThreadStatus::Idle,
            messages: Vec::new(),
            plan: None,
            usage: UsageTotals::default(),
            context: None,
            info: AgentInfo::default(),
            rate_limits: Vec::new(),
            session_id: None,
            model,
            error: None,
            limit: None,
            policy_denials: Vec::new(),
            policy_denied_total: 0,
            stop_reason: None,
            revision: 0,
            compacted_at_turn: None,
            auto_compact_off: false,
            queue: Vec::new(),
            queue_paused: false,
            reseed_pending: false,
            subagents: super::SubAgents::default(),
            agent,
            pricing,
            policy,
            tool_index: HashMap::new(),
            open: None,
            stream: None,
            claude_last_total: 0.0,
            context_window: None,
            title_set: false,
        }
    }

    /// Rebuild from persisted rows (a thread reopened after a restart). Busy statuses become
    /// `Idle`: nothing is running any more.
    pub fn from_stored(
        record: &ThreadRecord,
        messages: Vec<Message>,
        plan: Option<Plan>,
        pricing: Arc<PricingTable>,
        policy: CostPolicy,
    ) -> Self {
        let status = record.status;
        let title_set =
            !record.title.trim().is_empty() || messages.iter().any(|m| m.role == Role::User);
        let mut st = Self::new(
            record.id,
            record.agent.clone(),
            record.model.clone(),
            pricing,
            policy,
        );
        st.status = if status.is_busy() {
            ThreadStatus::Idle
        } else {
            status
        };
        st.session_id = record.agent_session_id.clone();
        st.title_set = title_set;
        st.plan = plan;
        st.messages = messages;
        st.recompute_usage();
        st
    }

    /// Recompute the thread totals from the messages it keeps (after loading or a rewind).
    pub(super) fn recompute_usage(&mut self) {
        let mut usage = UsageTotals::default();
        for m in &self.messages {
            if let Some(u) = m.usage {
                usage.input += u.input;
                usage.output += u.output;
                usage.cache_create += u.cache_create;
                usage.cache_read += u.cache_read;
            }
            if let Some(c) = m.cost {
                match c.source {
                    CostSource::Reported => usage.cost_reported_usd += c.usd,
                    CostSource::Estimated => usage.cost_estimated_usd += c.usd,
                }
            }
        }
        self.usage = usage;
        self.claude_last_total = 0.0;
        self.context = None;
    }

    /// Rewind the conversation to `seq`: drop that message and everything after it (the next
    /// message the user sends takes its place), forget the session and ask for a seed with the
    /// surviving history on the next turn. Returns the records the runtime must persist.
    pub fn truncate_from(&mut self, seq: u32) -> Effects {
        let mut fx = Effects::default();
        self.open = None;
        self.stream = None;
        self.tool_index.clear();
        let keep = (seq as usize).min(self.messages.len());
        if keep < self.messages.len() {
            self.messages.truncate(keep);
            fx.changed.messages = true;
            fx.persist.push(Persist::Truncate(seq));
        }
        self.error = None;
        self.limit = None;
        self.stop_reason = None;
        self.policy_denials.clear();
        self.policy_denied_total = 0;
        self.session_id = None;
        self.recompute_usage();
        fx.changed.usage = true;
        let reseed = !self.messages.is_empty();
        if self.reseed_pending != reseed {
            self.reseed_pending = reseed;
            fx.persist.push(Persist::Reseed(reseed));
        }
        if self.status != ThreadStatus::Idle {
            self.status = ThreadStatus::Idle;
            fx.changed.status = true;
            fx.persist.push(Persist::Status(ThreadStatus::Idle));
        }
        fx.changed.list = true;
        self.bump(&fx);
        fx
    }

    /// The seed prompt was delivered to a fresh agent session: no seeding is owed any more.
    pub fn clear_reseed(&mut self) -> Effects {
        let mut fx = Effects::default();
        if self.reseed_pending {
            self.reseed_pending = false;
            fx.persist.push(Persist::Reseed(false));
        }
        fx
    }

    pub fn agent(&self) -> &AgentKind {
        &self.agent
    }

    /// The thread now talks to another agent / model: pricing follows, and the Claude running
    /// total restarts (a new process starts at zero).
    pub fn set_agent(&mut self, agent: AgentKind, model: Option<String>, keep_session: bool) {
        self.agent = agent;
        self.limit = None;
        self.model = model;
        self.claude_last_total = 0.0;
        self.context = None;
        self.context_window = None;
        if !keep_session {
            self.session_id = None;
        }
    }

    /// Record the checkpoint taken before the user message `seq` (and persist the message again).
    pub fn attach_checkpoint(&mut self, seq: u32, cp: CheckpointRef) -> Effects {
        let mut fx = Effects::default();
        if let Some(m) = self.messages.get_mut(seq as usize) {
            m.checkpoint = Some(cp);
            fx.changed.messages = true;
            fx.persist
                .push(Persist::Message(self.write_of(seq as usize)));
        }
        self.bump(&fx);
        fx
    }

    /// A new agent process was started for this thread (resets cumulative cost baselines).
    pub fn driver_restarted(&mut self) {
        self.claude_last_total = 0.0;
    }

    /// The thread has a title now (do not derive one from the first message).
    pub fn mark_titled(&mut self) {
        self.title_set = true;
    }

    /// Number of user turns so far.
    pub fn turn_count(&self) -> usize {
        self.messages
            .iter()
            .filter(|m| m.role == Role::User)
            .count()
    }

    /// Tokens of the last turn: the newest assistant message that has usage.
    pub fn last_turn_tokens(&self) -> Option<TurnTokens> {
        let m = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == Role::Assistant && m.usage.is_some())?;
        let u = m.usage?;
        Some(TurnTokens {
            input: u.input,
            output: u.output,
            cache_create: u.cache_create,
            cache_read: u.cache_read,
            cost_usd: m.cost.map(|c| c.usd),
            cost_exact: m.cost.is_some_and(|c| c.source == CostSource::Reported),
        })
    }

    /// What the auto-compaction decision needs, read from this thread now.
    pub fn compact_facts(&self, setting: CompactSetting, native: bool) -> CompactFacts {
        CompactFacts {
            busy: self.status.is_busy(),
            percent: self.context.map(|c| c.percent),
            turns: self.turn_count(),
            compacted_at_turn: self.compacted_at_turn,
            native,
            setting,
            thread_off: self.auto_compact_off,
        }
    }

    /// Approval rows waiting for an answer (only the open turn can have any).
    pub fn pending_approvals(&self) -> Vec<&ApprovalRow> {
        let Some(i) = self.open else {
            return Vec::new();
        };
        self.messages[i]
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Approval(a) if a.state == ApprovalState::Pending => Some(a),
                _ => None,
            })
            .collect()
    }

    /// The assistant message being produced, if any.
    pub fn open_message(&self) -> Option<&Message> {
        self.open.map(|i| &self.messages[i])
    }

    pub fn last_assistant(&self) -> Option<&Message> {
        self.messages
            .iter()
            .rev()
            .find(|m| m.role == Role::Assistant)
    }

    pub(super) fn bump(&mut self, e: &Effects) {
        if e.changed.any() {
            self.revision += 1;
        }
    }

    // ----- user side -------------------------------------------------------

    /// Record a user message (a turn is about to start). Marks the thread `Working`.
    pub fn begin_user_message(
        &mut self,
        text: &str,
        attachments: Vec<PathBuf>,
        checkpoint: Option<CheckpointRef>,
        now_ms: i64,
    ) -> Effects {
        let mut fx = self.finalize_open(now_ms);
        self.error = None;
        self.limit = None;
        self.policy_denials.clear();
        self.policy_denied_total = 0;
        self.stop_reason = None;
        let seq = self.messages.len() as u32;
        self.messages.push(Message {
            seq,
            role: Role::User,
            created_ms: now_ms,
            blocks: vec![Block::Text {
                text: text.to_string(),
            }],
            usage: None,
            cost: None,
            attachments,
            checkpoint,
            streaming: false,
        });
        fx.changed.messages = true;
        fx.persist
            .push(Persist::Message(self.write_of(self.messages.len() - 1)));
        if !self.title_set {
            self.title_set = true;
            let title = auto_title(text);
            if !title.is_empty() {
                fx.persist.push(Persist::Title(title));
                fx.changed.list = true;
            }
        }
        if self.status != ThreadStatus::Working {
            self.status = ThreadStatus::Working;
            fx.changed.status = true;
            fx.persist.push(Persist::Status(ThreadStatus::Working));
        }
        self.bump(&fx);
        fx
    }

    /// Record a local system note (agent switched, start failure...).
    pub fn add_system_message(&mut self, text: &str, now_ms: i64) -> Effects {
        let mut fx = self.finalize_open(now_ms);
        let seq = self.messages.len() as u32;
        self.messages.push(Message {
            seq,
            role: Role::System,
            created_ms: now_ms,
            blocks: vec![Block::Text {
                text: text.to_string(),
            }],
            usage: None,
            cost: None,
            attachments: Vec::new(),
            checkpoint: None,
            streaming: false,
        });
        fx.changed.messages = true;
        fx.persist
            .push(Persist::Message(self.write_of(self.messages.len() - 1)));
        self.bump(&fx);
        fx
    }

    // ----- queue (messages sent while the agent is busy) -------------------

    /// The redacted copy stored in `chat.db`.
    fn queued_write(&self) -> Vec<QueuedMessage> {
        self.queue
            .iter()
            .map(|q| QueuedMessage {
                text: redact_text(&q.text),
                ..q.clone()
            })
            .collect()
    }

    fn queue_effects(&self) -> Effects {
        Effects {
            changed: Changed {
                queue: true,
                ..Changed::default()
            },
            persist: vec![Persist::Queue(self.queued_write())],
        }
    }

    /// Add a message to the end of the queue.
    pub fn enqueue(&mut self, text: String, attachments: Vec<PathBuf>, now_ms: i64) -> Effects {
        let id = self.queue.iter().map(|q| q.id).max().unwrap_or(0) + 1;
        self.queue.push(QueuedMessage {
            id,
            text,
            attachments,
            created_ms: now_ms,
        });
        let fx = self.queue_effects();
        self.bump(&fx);
        fx
    }

    /// Replace the text of a queued message (`None`: unknown id).
    pub fn queue_edit(&mut self, id: i64, text: String) -> Option<Effects> {
        self.queue.iter_mut().find(|q| q.id == id)?.text = text;
        let fx = self.queue_effects();
        self.bump(&fx);
        Some(fx)
    }

    /// Drop a queued message (`None`: unknown id).
    pub fn queue_remove(&mut self, id: i64) -> Option<Effects> {
        let at = self.queue.iter().position(|q| q.id == id)?;
        self.queue.remove(at);
        let fx = self.queue_effects();
        self.bump(&fx);
        Some(fx)
    }

    /// Take the first queued message out (to deliver it as a normal turn).
    pub fn take_first_queued(&mut self) -> (Option<QueuedMessage>, Effects) {
        if self.queue.is_empty() {
            return (None, Effects::default());
        }
        let msg = self.queue.remove(0);
        let fx = self.queue_effects();
        self.bump(&fx);
        (Some(msg), fx)
    }

    /// Take one concrete queued message out (`None`: unknown id).
    pub fn take_queued(&mut self, id: i64) -> (Option<QueuedMessage>, Effects) {
        let Some(at) = self.queue.iter().position(|q| q.id == id) else {
            return (None, Effects::default());
        };
        let msg = self.queue.remove(at);
        let fx = self.queue_effects();
        self.bump(&fx);
        (Some(msg), fx)
    }

    /// Load the persisted queue (no effects: the caller is rebuilding the state).
    pub fn set_queue(&mut self, queue: Vec<QueuedMessage>) {
        self.queue = queue;
        self.queue_paused = false;
    }

    /// Pause or resume automatic delivery of the queue.
    pub fn set_queue_paused(&mut self, paused: bool) -> Effects {
        let mut fx = Effects::default();
        if self.queue_paused != paused {
            self.queue_paused = paused;
            fx.changed.queue = true;
            fx.persist.push(Persist::Queue(self.queued_write()));
        }
        self.bump(&fx);
        fx
    }

    /// Records the usage limit that ended the turn (or clears it with `None`). Only the changes
    /// count: the same hit again is not a change.
    pub fn note_limit(&mut self, hit: Option<LimitHit>) -> Effects {
        let mut fx = Effects::default();
        match hit {
            // The same agent's limit again (a failed turn and the window the CLI reported, say):
            // keep the first detection (the host looks its alternatives up by that time) and only
            // fill in what it did not know: the window and the reset.
            Some(h) => match self.limit.as_mut().filter(|cur| cur.agent == h.agent) {
                Some(cur) => {
                    let window = if h.window == LimitWindow::Other {
                        cur.window
                    } else {
                        h.window
                    };
                    if window != cur.window {
                        cur.window = window;
                        fx.changed.status = true;
                    }
                    if cur.resets_at_ms.is_none() && h.resets_at_ms.is_some() {
                        cur.resets_at_ms = h.resets_at_ms;
                        fx.changed.status = true;
                    }
                }
                None => {
                    self.limit = Some(h);
                    fx.changed.status = true;
                }
            },
            None if self.limit.is_some() => {
                self.limit = None;
                fx.changed.status = true;
            }
            None => {}
        }
        self.bump(&fx);
        fx
    }

    /// Force the thread status (start failure, switch...). Persists when it changes.
    pub fn set_status(&mut self, status: ThreadStatus, error: Option<String>) -> Effects {
        let mut fx = Effects::default();
        if let Some(e) = error {
            self.error = Some(e);
        }
        if self.status != status {
            self.status = status;
            fx.changed.status = true;
            fx.persist.push(Persist::Status(status));
        }
        self.bump(&fx);
        fx
    }

    /// The user answered an approval. `None` when the request is unknown (already answered or
    /// expired).
    pub fn resolve_approval(
        &mut self,
        request_id: &str,
        decision: ApprovalDecision,
        now_ms: i64,
    ) -> Option<Effects> {
        let i = self.open?;
        let row = self.messages[i].blocks.iter_mut().find_map(|b| match b {
            Block::Approval(a)
                if a.request_id == request_id && a.state == ApprovalState::Pending =>
            {
                Some(a)
            }
            _ => None,
        })?;
        row.state = match decision {
            ApprovalDecision::Allow => ApprovalState::Allowed,
            ApprovalDecision::Deny => ApprovalState::Denied,
            ApprovalDecision::Always => ApprovalState::AlwaysAllowed,
        };
        row.decided_ms = Some(now_ms);
        let write = ApprovalWrite {
            request_id: row.request_id.clone(),
            tool: row.tool.clone(),
            detail: redact_text(&row.detail),
            decision: Some(decision.as_str().to_string()),
            decided_ms: Some(now_ms),
        };
        let mut fx = Effects::default();
        fx.changed.approvals = true;
        fx.changed.messages = true;
        fx.persist.push(Persist::Approval(write));
        if self.status == ThreadStatus::WaitingForInput && self.pending_approvals().is_empty() {
            self.status = ThreadStatus::Working;
            fx.changed.status = true;
            fx.persist.push(Persist::Status(ThreadStatus::Working));
        }
        self.bump(&fx);
        Some(fx)
    }
}
