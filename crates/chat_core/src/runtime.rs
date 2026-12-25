//! `ThreadRuntime`: the live side of a thread. Owns the agent process (spawned lazily on the
//! first `send`), folds its events into a [`ThreadState`], persists finished messages and
//! notifies the UI.
//!
//! Threads: none while the thread is only open. After the first command there is one **worker**
//! (executes commands in order: send, approve, switch... so none of them blocks the caller) and,
//! while an agent process is alive, one **event pump**. Both block in the kernel when idle: a
//! quiet thread costs no CPU. Updates reach the UI through [`ThreadUpdate`], at most one per
//! 16 ms per thread (bursts of events are folded into one).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use agents_driver::{AgentEvent, AgentKind, AgentStatus, PermissionMode, ThreadConfig};
use agents_svc::PricingTable;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use futures::StreamExt;
use parking_lot::{Condvar, Mutex, RwLock};

use crate::db::{ChatDb, StoredMessage};
use crate::error::{ChatError, Result};
use crate::handoff::{build_handoff, HandoffInput};
use crate::hooks::{
    driver_err_text, owner_agent_name, AgentControl, DriverFactory, JobHandle, OwnerInfo,
    ProcessHooks,
};
use crate::model::{
    agent_label, now_ms, should_checkpoint, ApprovalDecision, ThreadId, ThreadRecord, ThreadStatus,
};
use crate::rewind::{rewind_point, seed_prompt, RewindPoint};
use crate::state::{
    message_from_row, Changed, CheckpointRef, CostPolicy, Effects, Message, Persist, Plan,
    QueuedMessage, ThreadState,
};

/// Minimum spacing between two [`ThreadUpdate`]s of the same thread.
pub const MIN_UPDATE_INTERVAL: Duration = Duration::from_millis(16);

/// "Something changed in thread `thread_id`": re-read what you display (`with_state`).
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadUpdate {
    pub thread_id: ThreadId,
    /// `ThreadState::revision` after the change.
    pub revision: u64,
    /// Live status (so the sidebar needs no extra read).
    pub status: ThreadStatus,
    pub changed: Changed,
}

/// Everything runtimes share with the store.
/// A short standing instruction for the chats of an agent (and Claude account folder, when it is
/// not the default one): `None` when there is nothing to say. Called off the UI thread.
pub type SessionNote = Arc<dyn Fn(&AgentKind, Option<&str>) -> Option<String> + Send + Sync>;

pub(crate) struct Shared {
    pub db: ChatDb,
    pub factory: Arc<dyn DriverFactory>,
    pub hooks: Option<Arc<dyn ProcessHooks>>,
    pub pricing: Arc<PricingTable>,
    pub policy: CostPolicy,
    /// Save the open assistant message at most this often while it streams (`None`: only when the
    /// turn ends). See [`crate::ChatStoreBuilder::live_save`].
    pub live_save: Option<Duration>,
    /// See [`crate::ChatStoreBuilder::session_note`].
    pub session_note: Option<SessionNote>,
    subs: Mutex<Vec<UnboundedSender<ThreadUpdate>>>,
}

impl Shared {
    pub fn new(
        db: ChatDb,
        factory: Arc<dyn DriverFactory>,
        hooks: Option<Arc<dyn ProcessHooks>>,
        pricing: Arc<PricingTable>,
        policy: CostPolicy,
        live_save: Option<Duration>,
    ) -> Self {
        Self {
            db,
            factory,
            hooks,
            pricing,
            policy,
            live_save,
            session_note: None,
            subs: Mutex::new(Vec::new()),
        }
    }

    pub fn subscribe(&self) -> UnboundedReceiver<ThreadUpdate> {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        self.subs.lock().push(tx);
        rx
    }

    pub fn publish(&self, u: ThreadUpdate) {
        self.subs
            .lock()
            .retain(|s| s.unbounded_send(u.clone()).is_ok());
    }
}

enum Cmd {
    Send {
        text: String,
        attachments: Vec<PathBuf>,
    },
    /// Deliver the queued message `id` now, interrupting the current turn if it is running.
    SendQueuedNow {
        id: i64,
    },
    /// Clear the pause and let the queue go on after the current turn.
    ResumeQueue,
    /// The agent reported the end of a turn (`success`: `Done` vs `Error` / exit).
    TurnFinished {
        success: bool,
    },
    Interrupt,
    Approve {
        request_id: String,
        decision: ApprovalDecision,
    },
    /// Deny an approval with a message for the agent (plan "Seguir refinando").
    RejectWithMessage {
        request_id: String,
        message: String,
    },
    /// Answer a structured question request (Claude `AskUserQuestion`).
    AnswerQuestions {
        request_id: String,
        answers: serde_json::Value,
    },
    Switch {
        agent: AgentKind,
        model: Option<String>,
        effort: Option<String>,
    },
    SetPermission(PermissionMode),
    /// Rewind the thread to the user message `seq` (see [`ThreadRuntime::rewind_to`]).
    Rewind { seq: u32 },
    /// Move the thread to another Claude account (`config_dir`, `None` = the default one) and
    /// keep the conversation; `label` is the account's name for the system message.
    SwitchAccount {
        config_dir: Option<String>,
        label: String,
        share_from_default: bool,
    },
    /// A request that is not a user message (context, MCP, live mode).
    Control(agents_driver::ControlRequest),
    /// Switch the pill on the running Claude session (`set_permission_mode`), no restart.
    LiveMode(PermissionMode),
    /// The pump saw the agent process exit.
    DriverExited {
        gen: u64,
    },
    Close {
        reply: Option<std::sync::mpsc::SyncSender<()>>,
    },
}

enum Slot {
    NotStarted,
    Running {
        tx: Sender<Cmd>,
        handle: Option<JoinHandle<()>>,
    },
    Closed,
}

pub(crate) struct Core {
    id: ThreadId,
    shared: Arc<Shared>,
    record: Mutex<ThreadRecord>,
    state: RwLock<ThreadState>,
    cv_lock: Mutex<()>,
    cv: Condvar,
    slot: Mutex<Slot>,
    /// Generation of the current agent process; events of older ones are ignored.
    gen: AtomicU64,
    /// Tools the user answered "Always" for (agents without a native grant).
    always: Mutex<HashSet<String>>,
    last_emit: Mutex<Option<Instant>>,
    /// Hidden context (the user's taste) for the next turn only: it goes in front of the prompt
    /// the agent receives; the conversation never shows it.
    next_context: Mutex<Option<String>>,
    session_context: Mutex<Option<String>>,
    /// The user turned the project memory off for this thread (`thread_prefs`).
    memory_off: AtomicBool,
    /// What the database said when the state was last loaded (see [`ThreadRuntime::sync_from_db`]).
    stored: Mutex<StoredStamp>,
    /// Last mid-turn save of the open message (see [`Shared::live_save`]).
    last_live_save: Mutex<Option<Instant>>,
}

/// Cheap fingerprint of a stored thread: every write to its messages or status moves it.
type StoredStamp = (i64, ThreadStatus, usize);

fn stored_stamp(db: &ChatDb, record: &ThreadRecord) -> Result<StoredStamp> {
    Ok((
        record.updated_ms,
        record.status,
        db.message_count(record.id)?,
    ))
}

/// The state of a thread as the database has it.
fn load_state(shared: &Shared, record: &ThreadRecord) -> Result<ThreadState> {
    let messages = decode_messages(shared.db.load_messages(record.id)?);
    let plan = load_plan(&shared.db, record.id);
    let mut state = ThreadState::from_stored(
        record,
        messages,
        plan,
        shared.pricing.clone(),
        shared.policy,
    );
    state.auto_compact_off = shared.db.auto_compact_off(record.id).unwrap_or(false);
    state.reseed_pending = shared.db.reseed_pending(record.id).unwrap_or(false);
    state.set_queue(shared.db.load_queue(record.id).unwrap_or_default());
    Ok(state)
}

/// Handle to the live thread. Cheap to clone; all clones share the same runtime.
#[derive(Clone)]
pub struct ThreadRuntime {
    core: Arc<Core>,
}

/// Alias used by the UI-facing docs: "the handle of an open thread".
pub type ThreadHandle = ThreadRuntime;

impl std::fmt::Debug for ThreadRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadRuntime")
            .field("id", &self.core.id)
            .finish()
    }
}

/// Decode the persisted messages of a thread.
pub(crate) fn decode_messages(rows: Vec<StoredMessage>) -> Vec<Message> {
    rows.into_iter()
        .map(|r| {
            message_from_row(
                r.seq,
                r.role,
                r.created_ms,
                &r.content_json,
                r.usage_json.as_deref(),
                r.cost_usd,
                r.cost_source.as_deref(),
            )
        })
        .collect()
}

pub(crate) fn load_plan(db: &ChatDb, id: ThreadId) -> Option<Plan> {
    db.load_plan(id)
        .ok()
        .flatten()
        .and_then(|j| serde_json::from_str(&j).ok())
}

impl ThreadRuntime {
    pub(crate) fn load(shared: Arc<Shared>, record: ThreadRecord) -> Result<ThreadRuntime> {
        // Before the messages: a write in between makes the next sync read them again.
        let stored = stored_stamp(&shared.db, &record)?;
        let state = load_state(&shared, &record)?;
        let memory_off = shared.db.memory_off(record.id).unwrap_or(false);
        Ok(ThreadRuntime {
            core: Arc::new(Core {
                id: record.id,
                shared,
                state: RwLock::new(state),
                record: Mutex::new(record),
                cv_lock: Mutex::new(()),
                cv: Condvar::new(),
                slot: Mutex::new(Slot::NotStarted),
                gen: AtomicU64::new(0),
                always: Mutex::new(HashSet::new()),
                last_emit: Mutex::new(None),
                next_context: Mutex::new(None),
                session_context: Mutex::new(None),
                memory_off: AtomicBool::new(memory_off),
                stored: Mutex::new(stored),
                last_live_save: Mutex::new(None),
            }),
        })
    }

    /// Re-read a thread that **another process** is writing (a delegated agent runs inside
    /// `selachi-agent`, which shares `chat.db`). Returns whether the conversation changed; views
    /// get a [`ThreadUpdate`]. A runtime that already ran something here owns its state and is left
    /// alone. Reads the database: call it off the UI thread.
    pub(crate) fn sync_from_db(&self) -> Result<bool> {
        let core = &self.core;
        if !matches!(*core.slot.lock(), Slot::NotStarted) {
            return Ok(false);
        }
        core.shared.db.flush()?;
        let Some(record) = core.shared.db.get_thread(core.id)? else {
            return Ok(false);
        };
        let stamp = stored_stamp(&core.shared.db, &record)?;
        if *core.stored.lock() == stamp {
            return Ok(false);
        }
        let mut fresh = load_state(&core.shared, &record)?;
        {
            // Held while swapping: `dispatch` cannot start a worker on the state being replaced.
            let slot = core.slot.lock();
            if !matches!(*slot, Slot::NotStarted) {
                return Ok(false);
            }
            let mut state = core.state.write();
            fresh.revision = state.revision + 1;
            *state = fresh;
            *core.record.lock() = record;
            *core.stored.lock() = stamp;
        }
        core.notify_waiters();
        core.emit(Changed {
            messages: true,
            ..Changed::default()
        });
        Ok(true)
    }

    pub fn id(&self) -> ThreadId {
        self.core.id
    }

    /// Thread metadata with the live status.
    pub fn record(&self) -> ThreadRecord {
        let mut r = self.core.record.lock().clone();
        r.status = self.core.state.read().status;
        r
    }

    pub fn status(&self) -> ThreadStatus {
        self.core.state.read().status
    }

    /// Read the state under a shared lock (keep the closure short; do not call back into the
    /// runtime from it).
    pub fn with_state<R>(&self, f: impl FnOnce(&ThreadState) -> R) -> R {
        f(&self.core.state.read())
    }

    /// Clone of the whole state (cheap enough for tests; prefer `with_state` while rendering).
    pub fn snapshot(&self) -> ThreadState {
        self.core.state.read().clone()
    }

    pub fn revision(&self) -> u64 {
        self.core.state.read().revision
    }

    /// Readable Markdown transcript of this thread (redacted, home directory as `~`).
    pub fn export_markdown(&self) -> String {
        let rec = self.record();
        let st = self.snapshot();
        crate::export::export_markdown(&crate::export::Conversation::new(
            &rec,
            &st.messages,
            st.plan.as_ref(),
        ))
    }

    /// Context pack to paste into another agent or person (redacted, home directory as `~`).
    pub fn export_handoff_pack(&self) -> String {
        let rec = self.record();
        let st = self.snapshot();
        crate::export::export_handoff_pack(&crate::export::Conversation::new(
            &rec,
            &st.messages,
            st.plan.as_ref(),
        ))
    }

    /// `selachi-chat/1` JSON of this thread, for [`crate::ChatStore::import_json`].
    pub fn export_json(&self) -> String {
        let rec = self.record();
        let st = self.snapshot();
        crate::export::export_json(&crate::export::Conversation::new(
            &rec,
            &st.messages,
            st.plan.as_ref(),
        ))
    }

    /// Send a user message. Returns immediately: the message appears in the state right away; a
    /// checkpoint (when configured), the agent spawn and the delivery happen on the worker.
    /// Start failures show up as a system message plus `status == Error`.
    ///
    /// `attachments` are appended to the prompt as a list of paths.
    pub fn send(&self, text: impl Into<String>, attachments: Vec<PathBuf>) -> Result<()> {
        let text = text.into();
        if text.trim().is_empty() && attachments.is_empty() {
            return Err(ChatError::Invalid("empty message".into()));
        }
        self.core.dispatch(Cmd::Send { text, attachments })
    }

    /// Hidden context for the next turn (e.g. [`crate::taste::TasteStore::block`]): the agent gets
    /// it in front of the message, the conversation shows only what the user typed. Call it right
    /// before [`Self::send`]; it is used once.
    pub fn set_next_context(&self, context: impl Into<String>) {
        *self.core.next_context.lock() = Some(context.into());
    }

    /// Hidden context for every new agent session of this thread (the project memory): it goes
    /// once, in front of the first prompt of a session that does not resume an earlier one (first
    /// message, after a rewind, after switching agent). `None` sends nothing.
    pub fn set_session_context(&self, context: Option<String>) {
        *self.core.session_context.lock() = context;
    }

    /// Whether the user turned the project memory off for this thread.
    pub fn memory_off(&self) -> bool {
        self.core.memory_off.load(Ordering::Relaxed)
    }

    /// Turn the project memory off or on for this thread (kept in the database).
    pub fn set_memory_off(&self, off: bool) -> Result<()> {
        self.core.shared.db.set_memory_off(self.core.id, off)?;
        self.core.memory_off.store(off, Ordering::Relaxed);
        Ok(())
    }

    /// Messages waiting for the current turn to finish, in delivery order.
    pub fn queued(&self) -> Vec<QueuedMessage> {
        self.core.state.read().queue.clone()
    }

    /// Whether automatic delivery of the queue is paused (the last turn failed or was
    /// interrupted). See [`Self::resume_queue`].
    pub fn queue_paused(&self) -> bool {
        self.core.state.read().queue_paused
    }

    /// Replace the text of a queued message.
    pub fn edit_queued(&self, id: i64, text: impl Into<String>) -> Result<()> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err(ChatError::Invalid("empty message".into()));
        }
        let fx = self.core.run_state(|st| match st.queue_edit(id, text) {
            Some(fx) => (fx, Some(())),
            None => (Effects::default(), None),
        });
        fx.ok_or_else(|| ChatError::NotFound(format!("queued message {id}")))
    }

    /// Remove a queued message.
    pub fn remove_queued(&self, id: i64) -> Result<()> {
        let found = self.core.run_state(|st| match st.queue_remove(id) {
            Some(fx) => (fx, Some(())),
            None => (Effects::default(), None),
        });
        found.ok_or_else(|| ChatError::NotFound(format!("queued message {id}")))
    }

    /// Interrupt the running turn (if any) and deliver this queued message right away. The rest
    /// of the queue keeps its order after it.
    pub fn send_queued_now(&self, id: i64) -> Result<()> {
        if !self.core.state.read().queue.iter().any(|q| q.id == id) {
            return Err(ChatError::NotFound(format!("queued message {id}")));
        }
        self.core.dispatch(Cmd::SendQueuedNow { id })
    }

    /// Resume automatic delivery after a failed / interrupted turn (sends the first queued
    /// message when the thread is idle).
    pub fn resume_queue(&self) -> Result<()> {
        self.core.dispatch(Cmd::ResumeQueue)
    }

    /// Abort the current turn (the session stays alive). No-op when nothing is running. A
    /// non-empty queue is paused (see [`Self::resume_queue`]).
    pub fn interrupt(&self) -> Result<()> {
        self.core.dispatch(Cmd::Interrupt)
    }

    /// "Restaurar hasta aquí": rewind the thread to the user message `seq`. Restores the workspace
    /// files from the checkpoint taken before that turn (when there is one), drops that message
    /// and every later one, forgets the agent session and seeds a fresh one with the surviving
    /// history on the next turn. The prompt is returned so the UI can put it back in the composer.
    ///
    /// Runs on the worker (the git restore may take a moment); refused while a turn is running.
    pub fn rewind_to(&self, seq: u32) -> Result<RewindPoint> {
        if self.status().is_busy() {
            return Err(ChatError::Invalid(
                "no se puede rebobinar mientras el agente trabaja; interrúmpelo primero".into(),
            ));
        }
        let point = self
            .with_state(|st| rewind_point(&st.messages, seq))
            .ok_or_else(|| ChatError::NotFound(format!("mensaje de usuario {seq}")))?;
        self.core.dispatch(Cmd::Rewind { seq })?;
        Ok(point)
    }

    /// Ask the agent to compact its context now (`/compact`, sent as the user text). Marks the
    /// thread so that automatic compaction does not run again before a new user turn.
    pub fn compact(&self) -> Result<()> {
        self.core.run_state(|st| {
            st.compacted_at_turn = Some(st.turn_count() + 1);
            let fx = Effects {
                changed: Changed {
                    usage: true,
                    ..Changed::default()
                },
                ..Effects::default()
            };
            (fx, ())
        });
        self.send(crate::compact::COMPACT_COMMAND, Vec::new())
    }

    /// Turn automatic compaction on or off for this thread (kept in the database).
    pub fn set_auto_compact_off(&self, off: bool) -> Result<()> {
        self.core
            .shared
            .db
            .set_auto_compact_off(self.core.id, off)?;
        self.core.run_state(|st| {
            st.auto_compact_off = off;
            let fx = Effects {
                changed: Changed {
                    usage: true,
                    ..Changed::default()
                },
                ..Effects::default()
            };
            (fx, ())
        });
        Ok(())
    }

    /// Answer a pending approval. `Always` also remembers the tool for the rest of this runtime
    /// (agents with a native grant, ACP, get `allow_always` too).
    pub fn approve(&self, request_id: &str, decision: ApprovalDecision) -> Result<()> {
        let known = self
            .core
            .state
            .read()
            .pending_approvals()
            .iter()
            .any(|a| a.request_id == request_id);
        if !known {
            return Err(ChatError::NotFound(format!("approval {request_id}")));
        }
        self.core.dispatch(Cmd::Approve {
            request_id: request_id.to_string(),
            decision,
        })
    }

    /// Approves a plan (`ExitPlanMode`) and moves the thread to `mode` live (Claude
    /// `set_permission_mode`). Unlike [`Self::set_permission_live`] it works while the turn waits
    /// on that very approval. The mode switch is queued after the allow: Claude restores its own
    /// mode when `ExitPlanMode` is accepted, so the later request is the one that sticks.
    pub fn accept_plan(&self, request_id: &str, mode: PermissionMode) -> Result<()> {
        let known = self
            .core
            .state
            .read()
            .pending_approvals()
            .iter()
            .any(|a| a.request_id == request_id);
        if !known {
            return Err(ChatError::NotFound(format!("approval {request_id}")));
        }
        let claude = self.core.record.lock().agent == AgentKind::ClaudeCode;
        self.core.dispatch(Cmd::Approve {
            request_id: request_id.to_string(),
            decision: ApprovalDecision::Allow,
        })?;
        if claude {
            self.core.dispatch(Cmd::LiveMode(mode))?;
        }
        Ok(())
    }

    /// Denies a pending approval with `message` for the agent (Claude carries it in the deny
    /// response; other agents get a plain deny).
    pub fn reject_with_message(&self, request_id: &str, message: &str) -> Result<()> {
        let known = self
            .core
            .state
            .read()
            .pending_approvals()
            .iter()
            .any(|a| a.request_id == request_id);
        if !known {
            return Err(ChatError::NotFound(format!("approval {request_id}")));
        }
        self.core.dispatch(Cmd::RejectWithMessage {
            request_id: request_id.to_string(),
            message: message.to_string(),
        })
    }

    /// Answers a structured question approval (Claude `AskUserQuestion`): the driver writes the
    /// protocol's `updatedInput.answers` and the approval is marked as answered.
    pub fn answer_questions(
        &self,
        request_id: &str,
        answers: &serde_json::Value,
    ) -> Result<()> {
        let known = self
            .core
            .state
            .read()
            .pending_approvals()
            .iter()
            .any(|a| a.request_id == request_id);
        if !known {
            return Err(ChatError::NotFound(format!("approval {request_id}")));
        }
        self.core.dispatch(Cmd::AnswerQuestions {
            request_id: request_id.to_string(),
            answers: answers.clone(),
        })
    }

    /// B7: move the thread to another agent and/or model. Runs on the worker: the old driver is
    /// shut down, the thread's agent/model are updated, and the new driver starts.
    ///
    /// * **Different agent** (or no session to resume): the new agent receives a Spanish handoff
    ///   message (last user goal, files touched, open plan items; see [`Self::handoff_preview`])
    ///   as its first message, and it is also recorded as a system message.
    /// * **Same agent, other model**: the session is resumed with the new model, no handoff.
    pub fn switch_agent_or_model(&self, agent: AgentKind, model: Option<String>) -> Result<()> {
        let effort = self.core.record.lock().effort.clone();
        self.core.dispatch(Cmd::Switch {
            agent,
            model,
            effort,
        })
    }

    /// [`Self::switch_agent_or_model`] that also sets the reasoning effort (`None` = the agent's
    /// default). Effort is dropped when the agent has no such knob.
    pub fn switch_with_effort(
        &self,
        agent: AgentKind,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<()> {
        self.core.dispatch(Cmd::Switch {
            agent,
            model,
            effort,
        })
    }

    /// The handoff text a switch to `to` would send now, built from what is stored (`None` when
    /// the thread has no user message yet). Blocks briefly (flushes the database).
    pub fn handoff_preview(
        &self,
        to: &AgentKind,
        to_model: Option<&str>,
    ) -> Result<Option<String>> {
        self.core.shared.db.flush()?;
        let from = self.core.record.lock().agent.clone();
        let messages = decode_messages(self.core.shared.db.load_messages(self.core.id)?);
        let plan = load_plan(&self.core.shared.db, self.core.id);
        Ok(build_handoff(&HandoffInput {
            from: &from,
            to,
            to_model,
            messages: &messages,
            plan: plan.as_ref(),
        }))
    }

    /// Change the permission pill. Takes effect by restarting the agent (resuming the session) on
    /// the next message; refused while a turn is running.
    pub fn set_permission_mode(&self, mode: PermissionMode) -> Result<()> {
        if self.status().is_busy() {
            return Err(ChatError::Invalid(
                "cannot change permissions during a turn".into(),
            ));
        }
        self.core.dispatch(Cmd::SetPermission(mode))
    }

    /// A local note in the transcript (a system message, nothing is sent to the agent): why a
    /// command is not available, what a native command did.
    pub fn note(&self, text: &str) {
        self.core
            .run_state(|st| (st.add_system_message(text, now_ms()), ()));
    }

    /// What the running agent can do (all false until its process runs).
    pub fn caps(&self) -> agents_driver::AgentCaps {
        self.core.state.read().info.caps
    }

    /// Ask the running agent for something that is not a message: exact context usage, MCP status,
    /// reconnecting / toggling a server. The answer arrives as state (`ThreadState::info`) with a
    /// `Changed::info` update. Errors when the agent is not running or does not support it.
    pub fn control(&self, req: agents_driver::ControlRequest) -> Result<()> {
        let caps = self.caps();
        let ok = match &req {
            agents_driver::ControlRequest::ContextUsage => caps.context_usage,
            agents_driver::ControlRequest::McpStatus
            | agents_driver::ControlRequest::McpReconnect(_)
            | agents_driver::ControlRequest::McpToggle { .. } => caps.mcp,
            agents_driver::ControlRequest::SetMode(_) => caps.live_mode,
        };
        if !ok {
            return Err(ChatError::Invalid(
                "the agent is not running or does not support this request".into(),
            ));
        }
        self.core.dispatch(Cmd::Control(req))
    }

    /// The Claude account folder (`CLAUDE_CONFIG_DIR`) this thread runs on; `None` = the default.
    pub fn config_dir(&self) -> Option<String> {
        self.core
            .shared
            .db
            .thread_config_dir(self.core.id)
            .unwrap_or_default()
    }

    /// Moves a Claude thread to another account without losing the conversation: the session is
    /// copied into the new account's folder and resumed there on the next message (the original
    /// account keeps its copy). `share_from_default` first copies the user's settings into the
    /// new folder (see `agents_driver::claude_account::share_settings`).
    pub fn switch_account(
        &self,
        config_dir: Option<String>,
        label: String,
        share_from_default: bool,
    ) -> Result<()> {
        if self.status().is_busy() {
            return Err(ChatError::Invalid(
                "cannot change account during a turn".into(),
            ));
        }
        self.core.dispatch(Cmd::SwitchAccount {
            config_dir,
            label,
            share_from_default,
        })
    }

    /// The permission pill, applied to the running session when the agent can switch modes live
    /// (Claude `set_permission_mode`), else by restarting it on the next message like
    /// [`Self::set_permission_mode`]. `Full` is a launch flag: moving to or from it restarts.
    pub fn set_permission_live(&self, mode: PermissionMode) -> Result<()> {
        if self.status().is_busy() {
            return Err(ChatError::Invalid(
                "cannot change permissions during a turn".into(),
            ));
        }
        let (agent, current) = {
            let r = self.core.record.lock();
            (r.agent.clone(), r.permission)
        };
        let live = self.caps().live_mode
            && agent == AgentKind::ClaudeCode
            && current != PermissionMode::Full
            && agents_driver::claude::mode_name(mode).is_some();
        if live {
            self.core.dispatch(Cmd::LiveMode(mode))
        } else {
            self.core.dispatch(Cmd::SetPermission(mode))
        }
    }

    /// Stop the agent, persist what is pending and release the process owner. Blocks until done
    /// (up to a few seconds: the agent gets a graceful shutdown first). Idempotent. A closed
    /// runtime cannot be reused: `ChatStore::open` makes a fresh one.
    pub fn close(&self) {
        self.core.close();
    }

    /// Keep the live record in step with a rename done through the store.
    pub(crate) fn set_title(&self, title: &str) {
        self.core.record.lock().title = title.to_string();
        self.core.state.write().mark_titled();
    }

    /// Keep the live record in step with a pin done through the store.
    pub(crate) fn set_pinned(&self, pinned: bool) {
        self.core.record.lock().pinned = pinned;
    }

    pub fn is_closed(&self) -> bool {
        matches!(*self.core.slot.lock(), Slot::Closed)
    }

    /// Block until `pred(state)` holds or `timeout` elapses (returns whether it held). Woken by
    /// state changes, no polling. Meant for tests and non-UI callers.
    pub fn wait_for(&self, timeout: Duration, mut pred: impl FnMut(&ThreadState) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut g = self.core.cv_lock.lock();
        loop {
            if pred(&self.core.state.read()) {
                return true;
            }
            if self.core.cv.wait_until(&mut g, deadline).timed_out() {
                return pred(&self.core.state.read());
            }
        }
    }
}

impl Core {
    fn dispatch(self: &Arc<Self>, cmd: Cmd) -> Result<()> {
        let mut slot = self.slot.lock();
        if matches!(*slot, Slot::NotStarted) {
            let (tx, rx) = channel();
            let core = self.clone();
            let handle = std::thread::Builder::new()
                .name(format!("chat-worker-{}", self.id))
                .spawn(move || {
                    Worker {
                        core,
                        rx,
                        driver: None,
                        job: None,
                        owner_open: false,
                        pending_force: None,
                        context_due: false,
                        note: None,
                    }
                    .run()
                })?;
            *slot = Slot::Running {
                tx,
                handle: Some(handle),
            };
        }
        match &*slot {
            Slot::Running { tx, .. } => tx.send(cmd).map_err(|_| ChatError::Closed),
            _ => Err(ChatError::Closed),
        }
    }

    fn close(self: &Arc<Self>) {
        let taken = {
            let mut slot = self.slot.lock();
            std::mem::replace(&mut *slot, Slot::Closed)
        };
        match taken {
            Slot::Running { tx, handle } => {
                let (rtx, rrx) = sync_channel(1);
                if tx.send(Cmd::Close { reply: Some(rtx) }).is_ok() {
                    let _ = rrx.recv_timeout(Duration::from_secs(15));
                }
                if let Some(h) = handle {
                    let _ = h.join();
                }
            }
            Slot::NotStarted => {
                let (fx, ()) = self.mutate(|st| (st.finalize_open(now_ms()), ()));
                self.commit(fx);
            }
            Slot::Closed => {}
        }
    }

    fn notify_waiters(&self) {
        let _g = self.cv_lock.lock();
        self.cv.notify_all();
    }

    /// Mutate the state; the caller commits the returned effects.
    fn mutate<R>(&self, f: impl FnOnce(&mut ThreadState) -> (Effects, R)) -> (Effects, R) {
        let mut st = self.state.write();
        f(&mut st)
    }

    /// Persist the effects, wake waiters and notify the UI.
    fn commit(&self, fx: Effects) {
        self.persist(&fx.persist);
        self.notify_waiters();
        self.emit(fx.changed);
    }

    fn run_state<R>(&self, f: impl FnOnce(&mut ThreadState) -> (Effects, R)) -> R {
        let (fx, r) = self.mutate(f);
        self.commit(fx);
        r
    }

    fn persist(&self, items: &[Persist]) {
        let db = &self.shared.db;
        let log = |what: &str, r: Result<()>| {
            if let Err(e) = r {
                log::warn!(
                    "chat_core: persisting {what} of thread {} failed: {e}",
                    self.id
                );
            }
        };
        for p in items {
            match p {
                Persist::Message(w) => log("message", db.upsert_message(self.id, w.clone())),
                Persist::Plan(j) => log("plan", db.save_plan(self.id, j.clone())),
                Persist::Approval(a) => log("approval", db.upsert_approval(self.id, a.clone())),
                Persist::Status(s) => {
                    self.record.lock().status = *s;
                    log("status", db.set_status(self.id, *s));
                }
                Persist::Session(s) => {
                    self.record.lock().agent_session_id = Some(s.clone());
                    log("session", db.set_session(self.id, Some(s.clone())));
                }
                Persist::Title(t) => {
                    self.record.lock().title = t.clone();
                    log("title", db.set_title(self.id, t.clone()));
                }
                Persist::Queue(q) => log("queue", db.save_queue(self.id, q.clone())),
                Persist::Truncate(from) => log("truncate", db.truncate_messages(self.id, *from)),
                Persist::Reseed(pending) => log("reseed", db.set_reseed_pending(self.id, *pending)),
            }
        }
    }

    /// Save the message being written, at most once per [`Shared::live_save`]. Driven by the
    /// agent's own events: no timer.
    fn save_open_message(&self) {
        let Some(every) = self.shared.live_save else {
            return;
        };
        let mut last = self.last_live_save.lock();
        if last.is_some_and(|t| t.elapsed() < every) {
            return;
        }
        let Some(w) = self.state.read().open_message_write() else {
            return;
        };
        *last = Some(Instant::now());
        self.persist(&[Persist::Message(w)]);
    }

    /// Time until the next update may be published.
    fn until_next_emit(&self) -> Duration {
        match *self.last_emit.lock() {
            Some(t) => MIN_UPDATE_INTERVAL.saturating_sub(t.elapsed()),
            None => Duration::ZERO,
        }
    }

    /// Publish an update, never closer than [`MIN_UPDATE_INTERVAL`] to the previous one.
    fn emit(&self, changed: Changed) {
        if !changed.any() {
            return;
        }
        let mut last = self.last_emit.lock();
        if let Some(t) = *last {
            let wait = MIN_UPDATE_INTERVAL.saturating_sub(t.elapsed());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        *last = Some(Instant::now());
        let (revision, status) = {
            let st = self.state.read();
            (st.revision, st.status)
        };
        self.shared.publish(ThreadUpdate {
            thread_id: self.id,
            revision,
            status,
            changed,
        });
    }

    /// Fold one event from the pump. `false`: the event belongs to a replaced process or the
    /// runtime is closed; the pump must stop.
    fn handle_event(self: &Arc<Self>, gen: u64, ev: AgentEvent, changed: &mut Changed) -> bool {
        if self.gen.load(Ordering::SeqCst) != gen || matches!(*self.slot.lock(), Slot::Closed) {
            return false;
        }
        let auto = match &ev {
            AgentEvent::ApprovalRequest { id, tool, .. } if self.always.lock().contains(tool) => {
                Some(id.clone())
            }
            _ => None,
        };
        let exited = matches!(ev, AgentEvent::Exited { .. });
        // End of a turn that the queue reacts to (`None`: not a turn boundary).
        let finished = match &ev {
            AgentEvent::Status(AgentStatus::Done) => Some(true),
            AgentEvent::Status(AgentStatus::Error(_)) => Some(false),
            AgentEvent::Exited { .. } => Some(false),
            _ => None,
        };
        let (fx, ()) = self.mutate(|st| (st.apply(ev, now_ms()), ()));
        self.persist(&fx.persist);
        if fx.changed.messages {
            self.save_open_message();
        }
        self.notify_waiters();
        changed.merge(fx.changed);
        if let Some(request_id) = auto {
            let _ = self.dispatch(Cmd::Approve {
                request_id,
                decision: ApprovalDecision::Always,
            });
        }
        if exited {
            let _ = self.dispatch(Cmd::DriverExited { gen });
        }
        if let Some(success) = finished {
            let _ = self.dispatch(Cmd::TurnFinished { success });
        }
        true
    }
}

fn pump(core: Arc<Core>, gen: u64, mut events: UnboundedReceiver<AgentEvent>) {
    let mut done = false;
    while !done {
        let Some(first) = futures::executor::block_on(events.next()) else {
            break;
        };
        let mut changed = Changed::default();
        if !core.handle_event(gen, first, &mut changed) {
            break;
        }
        // Hold back until the 16 ms slot opens, folding whatever arrives meanwhile.
        let wait = core.until_next_emit();
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        loop {
            match events.try_recv() {
                Ok(ev) => {
                    if !core.handle_event(gen, ev, &mut changed) {
                        done = true;
                        break;
                    }
                }
                Err(futures::channel::mpsc::TryRecvError::Closed) => {
                    done = true;
                    break;
                }
                Err(futures::channel::mpsc::TryRecvError::Empty) => break,
            }
        }
        core.emit(changed);
    }
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

struct Active {
    control: Box<dyn AgentControl>,
    gen: u64,
}

struct Worker {
    core: Arc<Core>,
    rx: Receiver<Cmd>,
    driver: Option<Active>,
    job: Option<JobHandle>,
    owner_open: bool,
    /// A message moved to the front by `send_queued_now`: delivered as soon as the turn it
    /// interrupted is over.
    pending_force: Option<(String, Vec<PathBuf>)>,
    /// The live agent started a new session that has not had its session context yet.
    context_due: bool,
    /// [`Shared::session_note`] for the live session, sent with its session context.
    note: Option<String>,
}

/// Prompt text plus the attachments: long pastes go inline (verbatim), the rest as paths.
fn compose_prompt(text: &str, attachments: &[PathBuf]) -> String {
    let mut out = text.to_string();
    let mut files = Vec::new();
    for p in attachments {
        match crate::pasted::read_inline(p) {
            Some(pasted) => {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(&crate::pasted::inline_block(&pasted));
            }
            None => files.push(p),
        }
    }
    if files.is_empty() {
        return out;
    }
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    // Drivers find image attachments by this header (`agents_driver::images`).
    out.push_str(agents_driver::images::ATTACHMENTS_HEADER);
    out.push('\n');
    for p in files {
        out.push_str(&format!("- {}\n", p.display()));
    }
    out
}

impl Worker {
    fn run(mut self) {
        while let Ok(cmd) = self.rx.recv() {
            match cmd {
                Cmd::Send { text, attachments } => self.on_send(text, attachments),
                Cmd::SendQueuedNow { id } => self.on_send_queued_now(id),
                Cmd::ResumeQueue => self.on_resume_queue(),
                Cmd::TurnFinished { success } => self.on_turn_finished(success),
                Cmd::Interrupt => self.on_interrupt(),
                Cmd::Approve {
                    request_id,
                    decision,
                } => self.on_approve(&request_id, decision),
                Cmd::RejectWithMessage {
                    request_id,
                    message,
                } => self.on_reject_with_message(&request_id, &message),
                Cmd::AnswerQuestions {
                    request_id,
                    answers,
                } => self.on_answer_questions(&request_id, answers),
                Cmd::Switch {
                    agent,
                    model,
                    effort,
                } => self.on_switch(agent, model, effort),
                Cmd::SetPermission(mode) => self.on_set_permission(mode),
                Cmd::Rewind { seq } => self.on_rewind(seq),
                Cmd::SwitchAccount {
                    config_dir,
                    label,
                    share_from_default,
                } => self.on_switch_account(config_dir, label, share_from_default),
                Cmd::Control(req) => self.on_control(req),
                Cmd::LiveMode(mode) => self.on_live_mode(mode),
                Cmd::DriverExited { gen } => {
                    if self.driver.as_ref().is_some_and(|d| d.gen == gen) {
                        if let Some(mut d) = self.driver.take() {
                            d.control.shutdown();
                        }
                    }
                }
                Cmd::Close { reply } => {
                    self.on_close();
                    if let Some(r) = reply {
                        let _ = r.send(());
                    }
                    return;
                }
            }
        }
        // The sender side vanished without a Close (runtime dropped): clean up anyway.
        self.on_close();
    }

    fn fail(&self, msg: String) {
        self.core.run_state(|st| {
            let mut fx = st.add_system_message(&msg, now_ms());
            fx.merge(st.set_status(ThreadStatus::Error, Some(msg.clone())));
            if !st.queue.is_empty() {
                fx.merge(st.set_queue_paused(true));
            }
            (fx, ())
        });
    }

    fn stop_driver(&mut self) {
        if let Some(mut d) = self.driver.take() {
            // Bump first so the old pump drops whatever the dying process still says.
            self.core.gen.fetch_add(1, Ordering::SeqCst);
            d.control.shutdown();
            self.core.state.write().info.caps = Default::default();
        }
    }

    fn ensure_driver(&mut self) -> std::result::Result<(), String> {
        if self.driver.is_some() {
            return Ok(());
        }
        let rec = self.core.record.lock().clone();
        let shared = self.core.shared.clone();
        if !self.owner_open {
            self.owner_open = true;
            if let Some(h) = &shared.hooks {
                self.job = h.open_owner(
                    self.core.id,
                    &OwnerInfo {
                        agent: owner_agent_name(&rec.agent),
                        label: rec.display_title().to_string(),
                        cwd: rec.cwd().to_path_buf(),
                    },
                );
            }
        }
        let mut cfg = ThreadConfig::new(rec.cwd());
        cfg.model = rec.model.clone();
        cfg.effort = rec.effort.clone();
        cfg.permission_mode = rec.permission;
        cfg.resume_session = rec.agent_session_id.clone();
        cfg.env = crate::delegation_env::delegation_env(rec.id.0, rec.permission, rec.link.depth);
        if rec.agent == AgentKind::ClaudeCode {
            // The account is fixed per thread: its sessions live under that folder.
            let dir = shared.db.thread_config_dir(rec.id).unwrap_or_default();
            cfg.env.push(agents_driver::proc::claude_config_env(dir.as_deref()));
            // `/chrome` is interactive-only; `-p` loads the Claude in Chrome tools only with the
            // flag (verified live, 2.1.x). Chat threads only: delegated agents stay without it.
            if rec.link.depth == 0 {
                cfg.extra_args.push("--chrome".into());
            }
        }
        self.context_due = cfg.resume_session.is_none();
        self.note = match &shared.session_note {
            Some(note) if self.context_due => {
                let dir = (rec.agent == AgentKind::ClaudeCode)
                    .then(|| shared.db.thread_config_dir(rec.id).unwrap_or_default())
                    .flatten();
                note(&rec.agent, dir.as_deref())
            }
            _ => None,
        };
        let spawned = shared
            .factory
            .spawn(&rec.agent, &cfg, self.job)
            .map_err(|e| driver_err_text(&e))?;
        let gen = self.core.gen.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut st = self.core.state.write();
            st.driver_restarted();
            st.info.caps = spawned.control.caps();
        }
        if let (Some(pid), Some(h)) = (spawned.pid, &shared.hooks) {
            h.register_root(self.core.id, pid);
        }
        let core = self.core.clone();
        let events = spawned.events;
        std::thread::Builder::new()
            .name(format!("chat-events-{}", self.core.id))
            .spawn(move || pump(core, gen, events))
            .map_err(|e| format!("No se pudo iniciar el hilo de eventos: {e}"))?;
        self.driver = Some(Active {
            control: spawned.control,
            gen,
        });
        Ok(())
    }

    /// Deliver `prompt` to the agent, starting (or restarting a dead) process as needed.
    fn deliver(&mut self, prompt: &str) -> std::result::Result<(), String> {
        for attempt in 0..2 {
            self.ensure_driver()?;
            let Some(d) = self.driver.as_mut() else {
                return Err("agente no disponible".into());
            };
            // A slash command must stay at the start of the prompt.
            let context = (self.context_due && !prompt.starts_with('/'))
                .then(|| {
                    let memory = self.core.session_context.lock().clone();
                    match (self.note.clone(), memory) {
                        (Some(note), Some(memory)) => Some(format!("{note}\n\n{memory}")),
                        (note, memory) => note.or(memory),
                    }
                })
                .flatten();
            let sent = match &context {
                Some(ctx) => d.control.send(&format!("{ctx}\n\n{prompt}")),
                None => d.control.send(prompt),
            };
            match sent {
                Ok(()) => {
                    if !prompt.starts_with('/') {
                        self.context_due = false;
                    }
                    return Ok(());
                }
                Err(agents_driver::DriverError::Closed) if attempt == 0 => {
                    // The process died between turns: drop it and resume the session once.
                    self.stop_driver();
                }
                Err(e) => return Err(format!("No se pudo enviar el mensaje al agente: {e}")),
            }
        }
        Err("El agente no responde".into())
    }

    /// A user message. While a turn runs it is queued instead of delivered (the transcript does
    /// not change until its turn starts).
    fn on_send(&mut self, text: String, attachments: Vec<PathBuf>) {
        if self.core.state.read().status.is_busy() {
            self.core
                .run_state(|st| (st.enqueue(text, attachments, now_ms()), ()));
            return;
        }
        self.deliver_turn(text, attachments);
    }

    fn deliver_turn(&mut self, text: String, attachments: Vec<PathBuf>) {
        let core = self.core.clone();
        // 0. A rewound thread starts a fresh agent session: seed it with the surviving history.
        let seed = {
            let rec = core.record.lock().clone();
            let st = core.state.read();
            if st.reseed_pending && !st.messages.is_empty() {
                Some(seed_prompt(&rec, &st.messages, st.plan.as_ref(), &text))
            } else {
                None
            }
        };
        // 1. The user message shows up immediately.
        let seq = core.run_state(|st| {
            let fx = st.begin_user_message(&text, attachments.clone(), None, now_ms());
            let seq = (st.messages.len() - 1) as u32;
            (fx, seq)
        });
        // 2. Safety net (A10): checkpoint before the turn.
        let rec = core.record.lock().clone();
        if rec.checkpoint_before_turn && should_checkpoint(rec.permission) {
            let turn = core.state.read().turn_count();
            match git_svc::Repo::discover(rec.cwd()) {
                Ok(Some(repo)) => {
                    let label = format!("antes del turno {turn}");
                    match repo.create_checkpoint(&label) {
                        Ok(cp) => {
                            let cp = CheckpointRef {
                                id: cp.id,
                                label: cp.label,
                            };
                            core.run_state(|st| (st.attach_checkpoint(seq, cp), ()));
                        }
                        Err(e) => {
                            log::warn!("chat_core: checkpoint failed: {e}");
                            core.run_state(|st| {
                                (
                                    st.add_system_message(
                                        &format!("No se pudo crear el checkpoint: {e}"),
                                        now_ms(),
                                    ),
                                    (),
                                )
                            });
                        }
                    }
                }
                Ok(None) => log::debug!(
                    "chat_core: {} is not a git repo, no checkpoint",
                    rec.cwd().display()
                ),
                Err(e) => log::warn!("chat_core: checkpoint discovery failed: {e}"),
            }
        }
        // 3. Deliver.
        let prompt = match seed {
            Some(seed) => compose_prompt(&seed, &attachments),
            None => compose_prompt(&text, &attachments),
        };
        let prompt = match core.next_context.lock().take() {
            Some(ctx) => format!("{ctx}\n\n{prompt}"),
            None => prompt,
        };
        match self.deliver(&prompt) {
            Ok(()) => {
                if core.state.read().reseed_pending {
                    core.run_state(|st| (st.clear_reseed(), ()));
                }
            }
            Err(msg) => self.fail(msg),
        }
    }

    /// "Restaurar hasta aquí" on the worker: restore the files from the turn's checkpoint first
    /// (an error there keeps the messages), then drop the message and everything after it and
    /// forget the agent session.
    fn on_rewind(&mut self, seq: u32) {
        let core = self.core.clone();
        let point = {
            let st = core.state.read();
            rewind_point(&st.messages, seq)
        };
        let Some(point) = point else {
            log::debug!("chat_core: rewind to unknown user message {seq}");
            return;
        };
        let rec = core.record.lock().clone();
        // 1. Files go back to the checkpoint taken before that turn.
        if let Some(cp) = &point.checkpoint {
            let restored = match git_svc::Repo::discover(rec.cwd()) {
                Ok(Some(repo)) => repo
                    .restore_checkpoint(&cp.id, git_svc::RestoreMode::All)
                    .map(|r| r.restored.len() + r.deleted.len())
                    .map_err(|e| e.to_string()),
                Ok(None) => Err("la carpeta del hilo no es un repositorio git".to_string()),
                Err(e) => Err(e.to_string()),
            };
            match restored {
                Ok(n) => log::debug!("chat_core: rewind restored {n} files"),
                Err(e) => {
                    core.run_state(|st| {
                        (
                            st.add_system_message(
                                &format!("No se pudo restaurar el proyecto a ese checkpoint: {e}"),
                                now_ms(),
                            ),
                            (),
                        )
                    });
                    return;
                }
            }
        }
        // 2. Nothing from the old session may reach the state any more.
        self.stop_driver();
        // 3. Drop the later messages and ask for a seed on the next turn.
        core.run_state(|st| (st.truncate_from(seq), ()));
        core.record.lock().agent_session_id = None;
        if let Err(e) = core.shared.db.set_session(core.id, None) {
            log::warn!("chat_core: clearing the session after a rewind failed: {e}");
        }
        core.notify_waiters();
    }

    fn on_interrupt(&mut self) {
        let busy = self.core.state.read().status.is_busy();
        if busy && !self.core.state.read().queue.is_empty() {
            self.core.run_state(|st| (st.set_queue_paused(true), ()));
        }
        if let Some(d) = self.driver.as_mut() {
            if let Err(e) = d.control.interrupt() {
                log::debug!("chat_core: interrupt: {e}");
            }
        }
    }

    fn on_send_queued_now(&mut self, id: i64) {
        let core = self.core.clone();
        let msg = core.run_state(|st| {
            let at = st.queue.iter().position(|q| q.id == id);
            match at {
                Some(_) => {
                    let (msg, fx) = st.take_queued(id);
                    (fx, msg)
                }
                None => (Effects::default(), None),
            }
        });
        let Some(msg) = msg else { return };
        let busy = core.state.read().status.is_busy();
        if busy && self.driver.is_some() {
            self.pending_force = Some((msg.text, msg.attachments));
            if let Some(d) = self.driver.as_mut() {
                if let Err(e) = d.control.interrupt() {
                    log::debug!("chat_core: interrupt for send-now: {e}");
                }
            }
        } else {
            self.deliver_turn(msg.text, msg.attachments);
        }
    }

    fn on_resume_queue(&mut self) {
        let core = self.core.clone();
        core.run_state(|st| (st.set_queue_paused(false), ()));
        if core.state.read().status.is_busy() {
            return;
        }
        let next = core.run_state(|st| {
            let (msg, fx) = st.take_first_queued();
            (fx, msg)
        });
        if let Some(msg) = next {
            self.deliver_turn(msg.text, msg.attachments);
        }
    }

    fn on_turn_finished(&mut self, success: bool) {
        let core = self.core.clone();
        if let Some((text, attachments)) = self.pending_force.take() {
            self.deliver_turn(text, attachments);
            return;
        }
        if !success {
            if !core.state.read().queue.is_empty() {
                core.run_state(|st| (st.set_queue_paused(true), ()));
            }
            return;
        }
        let paused = core.state.read().queue_paused;
        if paused || core.state.read().status.is_busy() {
            return;
        }
        let next = core.run_state(|st| {
            let (msg, fx) = st.take_first_queued();
            (fx, msg)
        });
        if let Some(msg) = next {
            self.deliver_turn(msg.text, msg.attachments);
        }
    }

    fn on_approve(&mut self, request_id: &str, decision: ApprovalDecision) {
        let core = self.core.clone();
        let tool = core
            .state
            .read()
            .pending_approvals()
            .iter()
            .find(|a| a.request_id == request_id)
            .map(|a| a.tool.clone());
        let Some(tool) = tool else { return };
        core.run_state(
            |st| match st.resolve_approval(request_id, decision, now_ms()) {
                Some(fx) => (fx, ()),
                None => (Effects::default(), ()),
            },
        );
        if decision == ApprovalDecision::Always {
            core.always.lock().insert(tool);
        }
        let Some(d) = self.driver.as_mut() else {
            return;
        };
        if let Err(e) = d.control.approve(request_id, decision) {
            log::warn!("chat_core: approve failed: {e}");
            self.fail(format!("No se pudo responder a la aprobación: {e}"));
        }
    }

    fn on_reject_with_message(&mut self, request_id: &str, message: &str) {
        let core = self.core.clone();
        let known = core
            .state
            .read()
            .pending_approvals()
            .iter()
            .any(|a| a.request_id == request_id);
        if !known {
            return;
        }
        core.run_state(
            |st| match st.resolve_approval(request_id, ApprovalDecision::Deny, now_ms()) {
                Some(fx) => (fx, ()),
                None => (Effects::default(), ()),
            },
        );
        let Some(d) = self.driver.as_mut() else {
            return;
        };
        if let Err(e) = d.control.reject_with_message(request_id, message) {
            log::warn!("chat_core: reject with message failed: {e}");
            self.fail(format!("No se pudo responder a la aprobación: {e}"));
        }
    }

    fn on_answer_questions(&mut self, request_id: &str, answers: serde_json::Value) {
        let Some(d) = self.driver.as_mut() else {
            self.fail("El agente no está disponible para responder".into());
            return;
        };
        match d.control.answer(request_id, &answers) {
            Ok(()) => {
                let core = self.core.clone();
                core.run_state(
                    |st| match st.resolve_approval(request_id, ApprovalDecision::Allow, now_ms())
                    {
                        Some(fx) => (fx, ()),
                        None => (Effects::default(), ()),
                    },
                );
            }
            Err(e) => {
                log::warn!("chat_core: answer questions failed: {e}");
                self.fail(format!("No se pudo responder a las preguntas: {e}"));
            }
        }
    }

    fn on_control(&mut self, req: agents_driver::ControlRequest) {
        let Some(d) = self.driver.as_mut() else {
            return;
        };
        if let Err(e) = d.control.control(req) {
            let msg = format!("No se pudo completar la petición al agente: {e}");
            self.core
                .run_state(|st| (st.add_system_message(&msg, now_ms()), ()));
        }
    }

    fn on_live_mode(&mut self, mode: PermissionMode) {
        let name = agents_driver::claude::mode_name(mode);
        let (Some(name), Some(d)) = (name, self.driver.as_mut()) else {
            return self.on_set_permission(mode);
        };
        if d.control
            .control(agents_driver::ControlRequest::SetMode(name.into()))
            .is_err()
        {
            return self.on_set_permission(mode);
        }
        let core = self.core.clone();
        core.record.lock().permission = mode;
        if let Err(e) = core.shared.db.set_permission(core.id, mode) {
            log::warn!("chat_core: persisting permission failed: {e}");
        }
        // A tool the user allowed "always" under another mode is asked again.
        core.always.lock().clear();
        core.notify_waiters();
        core.emit(Changed {
            list: true,
            status: true,
            ..Changed::default()
        });
    }

    fn on_set_permission(&mut self, mode: PermissionMode) {
        let core = self.core.clone();
        {
            let mut rec = core.record.lock();
            if rec.permission == mode {
                return;
            }
            rec.permission = mode;
        }
        if let Err(e) = core.shared.db.set_permission(core.id, mode) {
            log::warn!("chat_core: persisting permission failed: {e}");
        }
        // The CLI fixed its permission flags at spawn: restart on the next message (resume).
        self.stop_driver();
        core.always.lock().clear();
        core.notify_waiters();
        core.emit(Changed {
            list: true,
            status: true,
            ..Changed::default()
        });
    }

    fn on_switch_account(
        &mut self,
        config_dir: Option<String>,
        label: String,
        share_from_default: bool,
    ) {
        use agents_driver::claude_account::{copy_session, default_config_dir, share_settings};
        let core = self.core.clone();
        let rec = core.record.lock().clone();
        let old = core.shared.db.thread_config_dir(core.id).unwrap_or_default();
        let new = config_dir.filter(|d| !d.trim().is_empty());
        if rec.agent != AgentKind::ClaudeCode || old == new {
            return;
        }
        let folder = |d: &Option<String>| d.as_deref().map(PathBuf::from).or_else(default_config_dir);
        let (from, to) = (folder(&old), folder(&new));
        let mut note = format!("Cuenta de Claude cambiada a «{label}»");
        if let (Some(from), Some(to)) = (&from, &to) {
            if share_from_default {
                if let Some(Err(e)) = default_config_dir().map(|d| share_settings(&d, to)) {
                    log::warn!("chat_core: sharing settings failed: {e}");
                }
            }
            if let Some(id) = &rec.agent_session_id {
                match copy_session(from, to, id) {
                    Ok(true) => {}
                    Ok(false) => note.push_str("; no se encontró la sesión anterior, empieza de cero"),
                    Err(e) => {
                        let msg = format!("No se pudo copiar la sesión a la otra cuenta: {e}");
                        core.run_state(|st| (st.add_system_message(&msg, now_ms()), ()));
                        return;
                    }
                }
            }
        }
        if let Err(e) = core.shared.db.set_config_dir(core.id, new) {
            log::warn!("chat_core: persisting account failed: {e}");
            return;
        }
        // The CLI fixed its environment at spawn: restart on the next message (`--resume`).
        self.stop_driver();
        core.always.lock().clear();
        core.run_state(|st| (st.add_system_message(&note, now_ms()), ()));
        core.notify_waiters();
        core.emit(Changed {
            list: true,
            status: true,
            ..Changed::default()
        });
    }

    fn on_switch(&mut self, agent: AgentKind, model: Option<String>, effort: Option<String>) {
        let core = self.core.clone();
        let old = core.record.lock().clone();
        let effort = effort.filter(|_| agents_driver::supports_effort(&agent));
        if agent == old.agent && model == old.model && effort == old.effort {
            return;
        }
        let agent_changed = agent != old.agent;
        // 1. Close the open turn and make the stored copy current.
        core.run_state(|st| (st.finalize_open(now_ms()), ()));
        if let Err(e) = core.shared.db.flush() {
            log::warn!("chat_core: flush before switch failed: {e}");
        }
        // 2. Handoff text from what is stored (not for a plain model change that can resume).
        let handoff = if agent_changed || old.agent_session_id.is_none() {
            let messages = core
                .shared
                .db
                .load_messages(core.id)
                .map(decode_messages)
                .unwrap_or_default();
            let plan = load_plan(&core.shared.db, core.id);
            build_handoff(&HandoffInput {
                from: &old.agent,
                to: &agent,
                to_model: model.as_deref(),
                messages: &messages,
                plan: plan.as_ref(),
            })
        } else {
            None
        };
        // 3. Stop the old agent; nothing from it may reach the state any more.
        self.stop_driver();
        core.always.lock().clear();
        // 4. Re-point the thread.
        let keep_session = !agent_changed;
        let session = if keep_session {
            old.agent_session_id
        } else {
            None
        };
        {
            let mut rec = core.record.lock();
            rec.agent = agent.clone();
            rec.model = model.clone();
            rec.effort = effort.clone();
            rec.agent_session_id = session.clone();
        }
        if let Err(e) = core
            .shared
            .db
            .set_agent(core.id, &agent, model.clone(), effort, session)
        {
            log::warn!("chat_core: persisting agent switch failed: {e}");
        }
        let note = match &model {
            Some(m) if !m.is_empty() => format!("Cambiado a {} · {m}", agent_label(&agent)),
            _ => format!("Cambiado a {}", agent_label(&agent)),
        };
        core.run_state(|st| {
            st.set_agent(agent.clone(), model.clone(), keep_session);
            let mut fx = st.add_system_message(&note, now_ms());
            fx.merge(st.set_status(ThreadStatus::Idle, None));
            fx.changed.list = true;
            (fx, ())
        });
        // 5. The new agent starts with the handoff.
        if let Some(text) = handoff {
            core.run_state(|st| {
                let mut fx = st.add_system_message(&format!("Traspaso enviado:\n{text}"), now_ms());
                fx.merge(st.set_status(ThreadStatus::Working, None));
                (fx, ())
            });
            if let Err(msg) = self.deliver(&text) {
                self.fail(msg);
            }
        }
    }

    fn on_close(&mut self) {
        let core = self.core.clone();
        core.run_state(|st| {
            let mut fx = st.finalize_open(now_ms());
            if st.status.is_busy() {
                fx.merge(st.set_status(ThreadStatus::Idle, None));
            }
            (fx, ())
        });
        self.stop_driver();
        if self.owner_open {
            if let Some(h) = &core.shared.hooks {
                h.close_owner(core.id);
            }
            self.owner_open = false;
        }
        if let Err(e) = core.shared.db.flush() {
            log::warn!("chat_core: flush on close failed: {e}");
        }
        core.notify_waiters();
    }
}
