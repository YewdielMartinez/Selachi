use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use chat_core::{ApprovalState, Block, Message, Role, ToolClass, ToolRun, ToolStatus};
use serde_json::Value;

use crate::events_log::LogEvent;

use super::types::*;

/// A `t` below this is "ms since the run started", not a Unix time.
const RELATIVE_T_BELOW: i64 = 100_000_000_000;

// ---------------------------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------------------------

/// The last `n` lines of `text` (blank lines at the end ignored) and whether lines were dropped.
pub fn last_lines(text: &str, n: usize) -> (String, bool) {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    if lines.len() <= n {
        return (lines.join("\n"), false);
    }
    (lines[lines.len() - n..].join("\n"), true)
}

/// A message is long enough to collapse (more lines than shown, or a lot of text).
pub fn needs_collapse(text: &str) -> bool {
    text.trim_end().lines().count() > MESSAGE_COLLAPSED_LINES || text.chars().count() > 360
}

/// First line, shortened to `max` chars with an ellipsis.
pub fn short(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if line.chars().count() <= max {
        line.to_string()
    } else {
        let cut: String = line.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

fn tail_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        s.to_string()
    } else {
        s.chars().skip(n - max).collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Source A: the chat thread
// ---------------------------------------------------------------------------------------------

fn input_str(input: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        input
            .get(*k)
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty())
    })
}

fn line_count(s: &str) -> u32 {
    s.lines().count().min(u32::MAX as usize) as u32
}

/// `(added, removed)` lines of an edit tool call, estimated from its input.
fn edit_counts(input: &Value) -> (Option<u32>, Option<u32>) {
    let old = input_str(input, &["old_string", "old_str", "old_text", "oldText"]);
    let new = input_str(
        input,
        &[
            "new_string",
            "new_str",
            "new_text",
            "newText",
            "content",
            "text",
        ],
    );
    if old.is_some() || new.is_some() {
        return (
            new.as_deref().map(line_count),
            old.as_deref().map(line_count),
        );
    }
    if let Some(patch) = input_str(input, &["diff", "patch"]) {
        let (mut a, mut r) = (0u32, 0u32);
        for l in patch.lines() {
            if l.starts_with("+++") || l.starts_with("---") {
                continue;
            }
            if l.starts_with('+') {
                a += 1;
            } else if l.starts_with('-') {
                r += 1;
            }
        }
        return (Some(a), Some(r));
    }
    (None, None)
}

pub(super) fn command_of(run: &ToolRun) -> String {
    input_str(&run.input, &["command", "cmd"]).unwrap_or_else(|| run.title.clone())
}

fn command_entry(run: &ToolRun, active: bool) -> CommandEntry {
    let status = match run.status {
        ToolStatus::Running if active => CommandStatus::Running,
        ToolStatus::Running => CommandStatus::Cancelled,
        ToolStatus::Ok => CommandStatus::Ok,
        ToolStatus::Failed => CommandStatus::Failed,
        ToolStatus::Cancelled => CommandStatus::Cancelled,
    };
    CommandEntry {
        command: command_of(run),
        status,
        exit_code: None,
        duration_ms: run.duration_ms(),
        output: run.summary.clone().unwrap_or_default(),
        pid: None,
        cpu_pct: None,
        rss_bytes: None,
    }
}

/// Turns the messages of a chat thread into feed events: the assistant's text, its commands and
/// edits, and the approvals. `thread_active` says whether a command that never reported back is
/// still running or was interrupted. User messages, thinking and read / search rows are not part of
/// the feed.
pub fn chat_events(messages: &[Message], thread_active: bool) -> Vec<ActivityEvent> {
    let mut out = Vec::new();
    let mut last_t = 0i64;
    let n_msgs = messages.len();
    for (mi, m) in messages.iter().enumerate() {
        if m.role != Role::Assistant {
            continue;
        }
        last_t = last_t.max(m.created_ms);
        let live_msg = m.streaming && mi + 1 == n_msgs;
        for (bi, b) in m.blocks.iter().enumerate() {
            let is_last_block = bi + 1 == m.blocks.len();
            match b {
                Block::Text { text } if !text.trim().is_empty() => {
                    out.push(ActivityEvent::new(
                        format!("m:{}.{bi}", m.seq),
                        last_t,
                        ActivityKind::Message {
                            text: text.clone(),
                            streaming: live_msg && is_last_block,
                        },
                    ));
                }
                Block::Command(run) => {
                    last_t = last_t.max(run.started_ms);
                    out.push(ActivityEvent::new(
                        format!("c:{}", run.id),
                        run.started_ms,
                        ActivityKind::Command(command_entry(run, thread_active)),
                    ));
                }
                Block::Tool(run) if run.class == ToolClass::Edit => {
                    last_t = last_t.max(run.started_ms);
                    let path = input_str(
                        &run.input,
                        &["file_path", "path", "filePath", "target_file", "file"],
                    )
                    .unwrap_or_else(|| run.title.clone());
                    let (added, removed) = edit_counts(&run.input);
                    out.push(ActivityEvent::new(
                        format!("f:{}", run.id),
                        run.started_ms,
                        ActivityKind::File {
                            path,
                            added,
                            removed,
                        },
                    ));
                }
                Block::Approval(a) => {
                    last_t = last_t.max(a.received_ms);
                    let outcome = match a.state {
                        ApprovalState::Pending => ApprovalOutcome::Requested,
                        ApprovalState::Allowed => ApprovalOutcome::Allowed,
                        ApprovalState::AlwaysAllowed => ApprovalOutcome::Always,
                        ApprovalState::Denied => ApprovalOutcome::Denied,
                        ApprovalState::Expired => ApprovalOutcome::Expired,
                    };
                    let subject = if a.detail.trim().is_empty() {
                        a.tool.clone()
                    } else {
                        format!("{} · {}", a.tool, a.detail)
                    };
                    out.push(ActivityEvent::new(
                        format!("a:{}", a.request_id),
                        a.received_ms,
                        ActivityKind::Approval {
                            subject,
                            outcome,
                            mode: None,
                            reason: None,
                        },
                    ));
                }
                _ => {}
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Source B: the events log
// ---------------------------------------------------------------------------------------------

/// Unix ms of a log `t`: values below 1e11 are relative to the run's start; 0 / unknown reuses
/// the previous event's time so the order is kept.
fn norm_t(t: i64, started_ms: Option<i64>, prev: i64) -> i64 {
    if t <= 0 {
        return prev;
    }
    if t < RELATIVE_T_BELOW {
        return started_ms.unwrap_or(0) + t;
    }
    t
}

pub(super) fn kind_is_command(kind: &str, has_command: bool) -> bool {
    match kind {
        "command" | "bash" | "shell" | "exec" | "execute" | "terminal" | "run" => true,
        "" => has_command,
        _ => false,
    }
}

/// The row text of a generic tool call (`other` / `read` kinds); `None` for commands and edits.
fn generic_tool_label(
    kind: &str,
    title: &Option<String>,
    path: &Option<String>,
    id: &str,
) -> Option<String> {
    match kind {
        "other" | "read" => Some(
            title
                .clone()
                .or_else(|| path.clone())
                .unwrap_or_else(|| id.to_string()),
        ),
        _ => None,
    }
}

/// Folds the log into feed events. `active`: the run is still going (the last message may be
/// streaming; a command that never ended is interrupted otherwise).
pub fn log_events(log: &[LogEvent], started_ms: Option<i64>, active: bool) -> Vec<ActivityEvent> {
    let mut out: Vec<ActivityEvent> = Vec::new();
    let mut cmds: HashMap<String, usize> = HashMap::new();
    let mut apprs: HashMap<String, usize> = HashMap::new();
    let mut open_msg: Option<usize> = None;
    let mut last_t = started_ms.unwrap_or(0);
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut unique = |base: String| -> String {
        let n = used.entry(base.clone()).or_insert(0);
        *n += 1;
        if *n == 1 { base } else { format!("{base}#{n}") }
    };
    for ev in log {
        let t = norm_t(ev.t(), started_ms, last_t);
        last_t = last_t.max(t);
        match ev {
            LogEvent::MessageDelta { text, .. } => {
                if let Some(ix) = open_msg
                    && let ActivityKind::Message { text: acc, .. } = &mut out[ix].kind
                {
                    acc.push_str(text);
                    if acc.chars().count() > MAX_MESSAGE_CHARS {
                        *acc = tail_chars(acc, MAX_MESSAGE_CHARS);
                    }
                } else {
                    out.push(ActivityEvent::new(
                        unique(format!("d:{t}")),
                        t,
                        ActivityKind::Message {
                            text: text.clone(),
                            streaming: false,
                        },
                    ));
                    open_msg = Some(out.len() - 1);
                }
            }
            LogEvent::ToolStart {
                id,
                kind,
                command,
                path,
                title,
                ..
            } => {
                open_msg = None;
                if let Some(label) = generic_tool_label(kind, title, path, id) {
                    // a generic tool call (search, MCP tool, read...): a row like a command, whose
                    // text is its label (+ arguments) and whose output is the result
                    out.push(ActivityEvent::new(
                        format!("c:{id}"),
                        t,
                        ActivityKind::Command(CommandEntry {
                            command: label,
                            status: CommandStatus::Running,
                            exit_code: None,
                            duration_ms: None,
                            output: String::new(),
                            pid: None,
                            cpu_pct: None,
                            rss_bytes: None,
                        }),
                    ));
                    cmds.insert(id.clone(), out.len() - 1);
                } else if kind_is_command(kind, command.is_some()) {
                    let entry = CommandEntry {
                        command: command.clone().unwrap_or_default(),
                        status: CommandStatus::Running,
                        exit_code: None,
                        duration_ms: None,
                        output: String::new(),
                        pid: None,
                        cpu_pct: None,
                        rss_bytes: None,
                    };
                    out.push(ActivityEvent::new(
                        format!("c:{id}"),
                        t,
                        ActivityKind::Command(entry),
                    ));
                    cmds.insert(id.clone(), out.len() - 1);
                }
            }
            LogEvent::ToolInput { id, args, .. } => {
                if let Some(&ix) = cmds.get(id)
                    && let ActivityKind::Command(c) = &mut out[ix].kind
                {
                    c.command = format!("{}  {args}", c.command);
                }
            }
            LogEvent::ToolEnd {
                id,
                exit_code,
                ok,
                duration_ms,
                output_tail,
                ..
            } => {
                open_msg = None;
                if let Some(&ix) = cmds.get(id) {
                    let started = out[ix].t_ms;
                    if let ActivityKind::Command(c) = &mut out[ix].kind {
                        c.exit_code = *exit_code;
                        c.status = match (exit_code, ok) {
                            (Some(0), _) => CommandStatus::Ok,
                            (Some(_), _) => CommandStatus::Failed,
                            (None, Some(false)) => CommandStatus::Failed,
                            (None, _) => CommandStatus::Ok,
                        };
                        c.duration_ms = duration_ms.or_else(|| (t > started).then(|| t - started));
                        if let Some(o) = output_tail {
                            c.output = o.clone();
                        }
                    }
                }
            }
            LogEvent::FileEdit {
                path,
                added,
                removed,
                ..
            } => {
                open_msg = None;
                out.push(ActivityEvent::new(
                    unique(format!("f:{t}:{path}")),
                    t,
                    ActivityKind::File {
                        path: path.clone(),
                        added: *added,
                        removed: *removed,
                    },
                ));
            }
            LogEvent::Approval {
                request,
                decision,
                mode,
                reason,
                subject,
                ..
            } => {
                open_msg = None;
                let outcome = ApprovalOutcome::parse(decision.as_deref());
                let existing = (!request.is_empty())
                    .then(|| apprs.get(request).copied())
                    .flatten();
                if let Some(ix) = existing {
                    if let ActivityKind::Approval {
                        subject: s,
                        outcome: o,
                        mode: m,
                        reason: r,
                    } = &mut out[ix].kind
                    {
                        *o = outcome;
                        if let Some(x) = subject
                            && s.is_empty()
                        {
                            *s = x.clone();
                        }
                        if mode.is_some() {
                            *m = mode.clone();
                        }
                        if reason.is_some() {
                            *r = reason.clone();
                        }
                    }
                } else {
                    out.push(ActivityEvent::new(
                        unique(format!("a:{request}")),
                        t,
                        ActivityKind::Approval {
                            // The harness writes the command asked for as the `request` itself.
                            subject: subject.clone().unwrap_or_else(|| request.clone()),
                            outcome,
                            mode: mode.clone(),
                            reason: reason.clone(),
                        },
                    ));
                    if !request.is_empty() {
                        apprs.insert(request.clone(), out.len() - 1);
                    }
                }
            }
            LogEvent::Status { .. } => {}
        }
    }
    if active {
        if let Some(ix) = open_msg
            && let ActivityKind::Message { streaming, .. } = &mut out[ix].kind
        {
            *streaming = true;
        }
    } else {
        for e in &mut out {
            if let ActivityKind::Command(c) = &mut e.kind
                && c.status == CommandStatus::Running
            {
                c.status = CommandStatus::Cancelled;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Merge
// ---------------------------------------------------------------------------------------------

fn merge_command(chat: &mut ActivityEvent, log: ActivityEvent) {
    let ActivityKind::Command(l) = log.kind else {
        return;
    };
    chat.t_ms = chat.t_ms.min(log.t_ms);
    if let ActivityKind::Command(c) = &mut chat.kind {
        if !l.command.is_empty() {
            c.command = l.command;
        }
        // The log knows the exit code and the output; the chat may be a step behind.
        if l.status != CommandStatus::Running || c.status == CommandStatus::Running {
            c.status = l.status;
        }
        if l.exit_code.is_some() {
            c.exit_code = l.exit_code;
        }
        if l.duration_ms.is_some() {
            c.duration_ms = l.duration_ms;
        }
        if !l.output.is_empty() {
            c.output = l.output;
        }
    }
}

fn has(events: &[ActivityEvent], f: impl Fn(&ActivityKind) -> bool) -> bool {
    events.iter().any(|e| f(&e.kind))
}

/// Merges the chat events with the log events (see the module docs for the rules), orders them by
/// time, caps them and redacts them.
pub fn build_feed(chat: Vec<ActivityEvent>, log: Vec<ActivityEvent>, active: bool) -> ActivityFeed {
    let chat_has_msg = has(&chat, |k| matches!(k, ActivityKind::Message { .. }));
    let log_has_file = has(&log, |k| matches!(k, ActivityKind::File { .. }));
    let log_has_appr = has(&log, |k| matches!(k, ActivityKind::Approval { .. }));

    let mut merged: Vec<ActivityEvent> = Vec::with_capacity(chat.len() + log.len());
    let mut cmd_at: HashMap<String, usize> = HashMap::new();
    for e in chat {
        let skip = match &e.kind {
            ActivityKind::File { .. } => log_has_file,
            ActivityKind::Approval { .. } => log_has_appr,
            _ => false,
        };
        if skip {
            continue;
        }
        if matches!(e.kind, ActivityKind::Command(_)) {
            cmd_at.insert(e.id.clone(), merged.len());
        }
        merged.push(e);
    }
    for e in log {
        match &e.kind {
            ActivityKind::Message { .. } if chat_has_msg => {}
            ActivityKind::Command(_) => {
                if let Some(&ix) = cmd_at.get(&e.id) {
                    merge_command(&mut merged[ix], e);
                } else {
                    merged.push(e);
                }
            }
            _ => merged.push(e),
        }
    }
    finish(merged, active, false)
}

/// The feed of a session the host read (an OpenCode node): capped, redacted and signed like the
/// others. Once the session is over nothing in it is still running.
pub fn session_feed(mut events: Vec<ActivityEvent>, active: bool) -> ActivityFeed {
    if !active {
        for e in &mut events {
            if let ActivityKind::Command(c) = &mut e.kind
                && c.status == CommandStatus::Running
            {
                c.status = CommandStatus::Cancelled;
            }
        }
    }
    finish(events, active, false)
}

/// Orders, caps, redacts and signs the events.
pub(super) fn finish(mut events: Vec<ActivityEvent>, active: bool, external: bool) -> ActivityFeed {
    events.sort_by_key(|e| e.t_ms);
    let dropped = events.len().saturating_sub(MAX_EVENTS);
    if dropped > 0 {
        events.drain(..dropped);
    }
    for e in &mut events {
        match &mut e.kind {
            ActivityKind::Message { text, .. } => {
                *text = store::redact(&tail_chars(text, MAX_MESSAGE_CHARS)).text;
            }
            // an assignment is read from its start
            ActivityKind::Prompt { text } => {
                let head: String = text.chars().take(MAX_MESSAGE_CHARS).collect();
                *text = store::redact(&head).text;
            }
            ActivityKind::Command(c) => {
                c.command = store::redact(&c.command).text;
                let (lines, _) = last_lines(&c.output, OUTPUT_MAX_LINES);
                c.output = store::redact(&lines).text;
            }
            ActivityKind::Approval {
                subject, reason, ..
            } => {
                *subject = store::redact(subject).text;
                if let Some(r) = reason {
                    *r = store::redact(r).text;
                }
            }
            ActivityKind::File { .. } => {}
        }
        let mut h = DefaultHasher::new();
        e.id.hash(&mut h);
        e.t_ms.hash(&mut h);
        format!("{:?}", e.kind).hash(&mut h);
        e.sig = h.finish();
    }
    ActivityFeed {
        events,
        active,
        dropped,
        external,
    }
}
