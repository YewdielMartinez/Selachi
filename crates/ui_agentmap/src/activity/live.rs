use std::ops::Range;

use chat_core::{Block, Message, Role, ToolClass};

use crate::events_log::LogEvent;
use crate::tree::NodeStatus;

use super::build::{command_of, finish, kind_is_command, short};
use super::types::*;

// ---------------------------------------------------------------------------------------------
// External agents: their child processes
// ---------------------------------------------------------------------------------------------

/// A child process of an external agent (what `agy` spawned: `cargo`, `git`...), as the host
/// samples it. The command line must be redacted by the host; the map redacts again.
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalChild {
    pub pid: u32,
    pub cmdline_redacted: String,
    /// Process start, Unix milliseconds (with the pid it identifies the process).
    pub started_ms: i64,
    /// End, Unix milliseconds (`None` while it runs). Filled by the map when the process vanishes.
    pub ended_ms: Option<i64>,
    pub exit_code: Option<i32>,
    pub cpu_pct: Option<f32>,
    pub rss_bytes: u64,
}

impl ExternalChild {
    pub fn is_running(&self) -> bool {
        self.ended_ms.is_none() && self.exit_code.is_none()
    }
}

/// The feed of an external node: each child process is a command (running while it lives).
pub fn external_feed(children: &[ExternalChild], now_ms: i64, active: bool) -> ActivityFeed {
    let events = children
        .iter()
        .map(|c| {
            let status = match (c.ended_ms, c.exit_code) {
                (None, None) => CommandStatus::Running,
                (_, Some(0)) | (Some(_), None) => CommandStatus::Ok,
                (_, Some(_)) => CommandStatus::Failed,
            };
            let end = c.ended_ms.unwrap_or(now_ms);
            ActivityEvent::new(
                format!("x:{}:{}", c.pid, c.started_ms),
                c.started_ms,
                ActivityKind::Command(CommandEntry {
                    command: c.cmdline_redacted.clone(),
                    status,
                    exit_code: c.exit_code.map(i64::from),
                    duration_ms: Some((end - c.started_ms).max(0)),
                    output: String::new(),
                    pid: Some(c.pid),
                    cpu_pct: c.is_running().then_some(c.cpu_pct).flatten(),
                    rss_bytes: (c.is_running() && c.rss_bytes > 0).then_some(c.rss_bytes),
                }),
            )
        })
        .collect();
    finish(events, active, true)
}

/// The line of an external node in the tree: its newest running child process.
pub fn external_live_line(children: &[ExternalChild]) -> Option<String> {
    children
        .iter()
        .filter(|c| c.is_running())
        .max_by_key(|c| c.started_ms)
        .map(|c| {
            format!(
                "ejecutando `{}`",
                short(&store::redact(&c.cmdline_redacted).text, 48)
            )
        })
}

// ---------------------------------------------------------------------------------------------
// Live line of a running node
// ---------------------------------------------------------------------------------------------

/// What the chat runtime says about a running thread (the fallback when the log is silent).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LiveHint {
    #[default]
    None,
    Writing,
    Thinking,
    Command(String),
}

/// What kind of event the log said last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LastKind {
    #[default]
    Unknown,
    Message,
    Tool,
    Approval,
}

/// A small fold of the log: open commands and pending approvals. Cheap to keep per running node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveTrack {
    /// `(tool id, command)` of the commands that started and have not ended.
    pub open: Vec<(String, String)>,
    /// `(request, subject)` of the approvals asked and not decided.
    pub pending: Vec<(String, String)>,
    pub last: LastKind,
}

impl LiveTrack {
    pub fn apply(&mut self, ev: &LogEvent) {
        match ev {
            LogEvent::MessageDelta { .. } => self.last = LastKind::Message,
            LogEvent::ToolStart {
                id, kind, command, ..
            } => {
                self.last = LastKind::Tool;
                if kind_is_command(kind, command.is_some()) {
                    self.open
                        .push((id.clone(), command.clone().unwrap_or_default()));
                    if self.open.len() > 32 {
                        self.open.remove(0);
                    }
                }
            }
            LogEvent::ToolEnd { id, .. } => {
                self.last = LastKind::Tool;
                self.open.retain(|(i, _)| i != id);
            }
            LogEvent::FileEdit { .. } => self.last = LastKind::Tool,
            LogEvent::ToolInput { .. } => {}
            LogEvent::Approval {
                request,
                decision,
                subject,
                ..
            } => {
                self.last = LastKind::Approval;
                self.pending.retain(|(r, _)| r != request);
                if ApprovalOutcome::parse(decision.as_deref()).is_pending() {
                    self.pending
                        .push((request.clone(), subject.clone().unwrap_or_default()));
                    if self.pending.len() > 16 {
                        self.pending.remove(0);
                    }
                }
            }
            LogEvent::Status { .. } => {}
        }
    }

    pub fn is_empty(&self) -> bool {
        self.last == LastKind::Unknown && self.open.is_empty() && self.pending.is_empty()
    }
}

/// The status line under a running node's name. `None` for nodes that are not in flight.
pub fn live_line(status: NodeStatus, track: &LiveTrack, hint: &LiveHint) -> Option<String> {
    let running = |cmd: &str| format!("ejecutando `{}`", short(cmd, 48));
    match status {
        NodeStatus::Waiting => {
            let subject = track
                .pending
                .last()
                .map(|(_, s)| short(s, 40))
                .filter(|s| !s.is_empty());
            Some(match subject {
                Some(s) => format!("esperando aprobación · `{s}`"),
                None => "esperando aprobación".to_string(),
            })
        }
        NodeStatus::Running => {
            if let Some((_, cmd)) = track.open.last()
                && !cmd.trim().is_empty()
            {
                return Some(running(cmd));
            }
            if let LiveHint::Command(cmd) = hint
                && !cmd.trim().is_empty()
            {
                return Some(running(cmd));
            }
            match (track.last, hint) {
                (LastKind::Message, _) | (_, LiveHint::Writing) => Some("escribiendo…".into()),
                (_, LiveHint::Thinking) => Some("pensando…".into()),
                _ => None,
            }
        }
        _ => None,
    }
}

/// What the chat runtime says about the newest assistant message of a running thread.
pub fn live_hint(messages: &[Message]) -> LiveHint {
    let Some(m) = messages.iter().rev().find(|m| m.role == Role::Assistant) else {
        return LiveHint::None;
    };
    if !m.streaming {
        return LiveHint::None;
    }
    if let Some(run) = m.tool_runs().filter(|r| r.is_running()).last()
        && run.class == ToolClass::Command
    {
        return LiveHint::Command(command_of(run));
    }
    match m.blocks.last() {
        Some(Block::Text { .. }) => LiveHint::Writing,
        Some(Block::Thinking(_)) => LiveHint::Thinking,
        _ => LiveHint::None,
    }
}

// ---------------------------------------------------------------------------------------------
// Row diffing for the virtualized list
// ---------------------------------------------------------------------------------------------

/// The one splice that turns the list of keys `old` into `new`: `(range of old replaced, count of
/// new items)`. `None` when they are equal. Appending is `old.len()..old.len()` + n.
pub fn diff_keys(old: &[u64], new: &[u64]) -> Option<(Range<usize>, usize)> {
    let mut p = 0;
    while p < old.len() && p < new.len() && old[p] == new[p] {
        p += 1;
    }
    if p == old.len() && p == new.len() {
        return None;
    }
    let mut s = 0;
    while s < old.len() - p && s < new.len() - p && old[old.len() - 1 - s] == new[new.len() - 1 - s]
    {
        s += 1;
    }
    Some((p..old.len() - s, new.len() - p - s))
}
