//! Reading a run back: the prompt that was sent plus the events log as a readable transcript.
//!
//! The data lives in two places the harness already writes: the run record (`final_prompt`, header
//! fields, usage) and `<run_id>.events.jsonl` ([`crate::events`], redacted and capped at write time).
//! This module only reads them: [`latest`] for MCP's opt-in `events` parameter, [`Renderer`] to turn
//! events into text, and [`show_cli`] for `selachi-agent show <run> [--follow]`.

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use crate::events::{EventBody, EventToolKind, RunEvent};
use crate::output::human_duration;
use crate::registry::RunRecord;

/// Most events one `agent_status` / `agent_result` call may ask for.
pub const MAX_EVENTS_PER_CALL: usize = 200;
/// Lines of a tool's output shown by [`Renderer`].
const OUTPUT_LINES: usize = 8;
/// How often `show --follow` looks at the file.
const FOLLOW_EVERY: Duration = Duration::from_millis(400);

/// Every readable event of the log at `path` (empty when there is none).
pub fn read_events(path: &Path) -> Vec<RunEvent> {
    std::fs::read_to_string(path)
        .map(|t| RunEvent::parse_all(&t))
        .unwrap_or_default()
}

/// The last `n` events and how many the log has in total.
pub fn latest(path: &Path, n: usize) -> (Vec<RunEvent>, usize) {
    let mut all = read_events(path);
    let total = all.len();
    let skip = total.saturating_sub(n.min(MAX_EVENTS_PER_CALL));
    all.drain(..skip);
    (all, total)
}

/// `structuredContent.transcript` for a tool result: the latest events as JSON plus the total.
pub fn latest_json(path: &Path, n: usize) -> (Value, String) {
    let (events, total) = latest(path, n);
    let t0 = events.first().map_or(0, |e| e.t);
    let mut r = Renderer::new(t0);
    let text: String = events.iter().map(|e| r.push(e)).collect();
    let value = json!({
        "total": total,
        "returned": events.len(),
        "events": events.iter().map(|e| serde_json::to_value(e).unwrap_or(Value::Null)).collect::<Vec<_>>(),
    });
    (value, text)
}

/// Turns events into text, one chunk per event. Assistant text arrives as many small deltas: they are
/// glued together on one line and a line break is added before anything else.
#[derive(Debug)]
pub struct Renderer {
    t0: i64,
    mid_line: bool,
}

impl Renderer {
    /// `t0`: the run's start (Unix ms); times are shown as `+12.3s` from it.
    pub fn new(t0: i64) -> Renderer {
        Renderer { t0, mid_line: false }
    }

    fn stamp(&self, t: i64) -> String {
        format!("[+{:.1}s]", (t - self.t0).max(0) as f64 / 1000.0)
    }

    /// The text of one event (empty for events that carry nothing worth reading).
    pub fn push(&mut self, ev: &RunEvent) -> String {
        if let EventBody::MessageDelta { text } = &ev.body {
            let mut out = String::new();
            if !self.mid_line {
                out.push_str(&format!("{} assistant: ", self.stamp(ev.t)));
            }
            out.push_str(text);
            self.mid_line = !text.ends_with('\n');
            return out;
        }
        let body = self.line(ev);
        if body.is_empty() {
            return body;
        }
        let lead = if self.mid_line { "\n" } else { "" };
        self.mid_line = false;
        format!("{lead}{body}")
    }

    fn line(&self, ev: &RunEvent) -> String {
        let at = self.stamp(ev.t);
        match &ev.body {
            EventBody::MessageDelta { .. } => String::new(),
            EventBody::ToolStart {
                id,
                kind,
                command,
                path,
                title,
            } => {
                let what = match kind {
                    EventToolKind::Command => command.clone().or_else(|| title.clone()),
                    EventToolKind::Edit | EventToolKind::Read => {
                        path.clone().or_else(|| title.clone())
                    }
                    EventToolKind::Other => title.clone(),
                }
                .unwrap_or_else(|| id.clone());
                let label = match kind {
                    EventToolKind::Command => "command",
                    EventToolKind::Edit => "edit",
                    EventToolKind::Read => "read",
                    EventToolKind::Other => "tool",
                };
                format!("{at} > {label}: {what}\n")
            }
            EventBody::ToolInput { args, .. } => format!("    args: {args}\n"),
            EventBody::ToolEnd {
                exit_code,
                duration_ms,
                output_tail,
                ok,
                ..
            } => {
                let mut s = format!(
                    "    <- {}{} ({})\n",
                    if *ok { "ok" } else { "failed" },
                    exit_code.map(|c| format!(", exit {c}")).unwrap_or_default(),
                    human_duration(*duration_ms),
                );
                let lines: Vec<&str> = output_tail.lines().collect();
                let from = lines.len().saturating_sub(OUTPUT_LINES);
                if from > 0 {
                    s.push_str(&format!("       ... ({from} earlier lines)\n"));
                }
                for l in &lines[from..] {
                    s.push_str("       ");
                    s.push_str(l);
                    s.push('\n');
                }
                s
            }
            EventBody::FileEdit {
                path,
                added,
                removed,
            } => format!("    ~ {path} +{added} -{removed}\n"),
            EventBody::Approval {
                request,
                decision,
                mode,
                reason,
            } => {
                let d = serde_json::to_value(decision)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default();
                let why = reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                format!("{at} ? approval {d} [{mode}]: {request}{why}\n")
            }
            EventBody::Status { status } => format!("{at} status: {status}\n"),
            EventBody::Truncated { limit_bytes } => format!(
                "{at} (log reached {} KB: the middle of the run is not kept)\n",
                limit_bytes / 1024
            ),
            EventBody::Gap { dropped } => {
                format!("{at} ... {dropped} events omitted ... \n")
            }
            EventBody::FollowUp { reason, text } => {
                format!("{at} follow-up ({reason}): {text}\n")
            }
            EventBody::LoopDetected {
                kind,
                detail,
                count,
            } => format!("{at} loop detected ({kind}, {count}x): {detail}\n"),
        }
    }
}

/// The header of `show`: who ran, how it ended, and the prompt that was sent.
pub fn header(rec: &RunRecord, with_prompt: bool) -> String {
    let end = rec.finished_ms.unwrap_or_else(chat_core::now_ms);
    let mut s = format!(
        "run {} | {} | {}{}{} | {}\n",
        rec.run_id,
        rec.status.as_str(),
        rec.agent,
        rec.model
            .as_deref()
            .map(|m| format!(" ({m})"))
            .unwrap_or_default(),
        rec.profile
            .as_deref()
            .map(|p| format!(" | profile {p}"))
            .unwrap_or_default(),
        human_duration(end - rec.started_ms),
    );
    if let Some(r) = &rec.result {
        s.push_str(&format!("tokens: {} billable\n", r.usage.billable));
    }
    if with_prompt {
        let prompt = rec.final_prompt.as_deref().unwrap_or(&rec.prompt);
        s.push_str("\n--- prompt sent ---\n");
        s.push_str(prompt.trim_end());
        s.push_str("\n--- transcript ---\n");
    }
    s
}

/// Reads what was appended to `path` after `offset`; returns the complete lines' events and the new
/// offset (a partial last line waits for the next call).
fn read_from(path: &Path, offset: u64) -> (Vec<RunEvent>, u64) {
    let Ok(mut f) = std::fs::File::open(path) else {
        return (Vec::new(), offset);
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = if len < offset { 0 } else { offset };
    if f.seek(SeekFrom::Start(start)).is_err() {
        return (Vec::new(), offset);
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return (Vec::new(), offset);
    }
    let end = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let text = String::from_utf8_lossy(&buf[..end]);
    (RunEvent::parse_all(&text), start + end as u64)
}

/// `selachi-agent show <run_id> [--follow] [--no-prompt] [--json]`. Returns the exit code.
pub fn show_cli(args: &[String]) -> i32 {
    let mut id: Option<&str> = None;
    let (mut follow, mut prompt, mut json_out) = (false, true, false);
    for a in args {
        match a.as_str() {
            "--follow" | "-f" => follow = true,
            "--no-prompt" => prompt = false,
            "--json" => json_out = true,
            "-h" | "--help" => {
                println!("usage: selachi-agent show <run_id> [--follow] [--no-prompt] [--json]");
                println!("  prints the prompt sent to the agent and what it did (messages, tools, commands)");
                println!("  --follow     keep printing while the run is in flight, until it ends");
                println!("  --no-prompt  skip the prompt");
                println!("  --json       one JSON object per line: the events of the log");
                return 0;
            }
            s if s.starts_with('-') => {
                eprintln!("selachi-agent: unknown option `{s}` (see `selachi-agent show --help`)");
                return 2;
            }
            s => {
                if id.replace(s).is_some() {
                    eprintln!("selachi-agent: `show` takes one run id");
                    return 2;
                }
            }
        }
    }
    let Some(id) = id else {
        eprintln!("selachi-agent: usage: selachi-agent show <run_id> [--follow]");
        return 2;
    };
    let h = match crate::cli::harness(false) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("selachi-agent: {e}");
            return 2;
        }
    };
    let mut rec = match h.record(id) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("selachi-agent: {e}");
            return 2;
        }
    };
    let path = h.registry().events_file(id);
    let mut out = std::io::stdout();
    if !json_out {
        let _ = write!(out, "{}", header(&rec, prompt));
    }
    let mut renderer = Renderer::new(rec.started_ms);
    let mut offset = 0u64;
    loop {
        let (events, next) = read_from(&path, offset);
        offset = next;
        for ev in &events {
            let _ = if json_out {
                writeln!(out, "{}", ev.to_line())
            } else {
                write!(out, "{}", renderer.push(ev))
            };
        }
        let _ = out.flush();
        if !follow || rec.status.is_final() {
            if follow && !events.is_empty() {
                // the run ended after the last look: one more pass picks up its closing events
                rec = h.record(id).unwrap_or(rec);
                continue;
            }
            break;
        }
        std::thread::sleep(FOLLOW_EVERY);
        match h.record(id) {
            Ok(r) => rec = r,
            Err(_) => break,
        }
    }
    if !json_out {
        let _ = writeln!(out);
        if events_missing(&path) {
            eprintln!("(this run has no events log: it started before logs existed or it was removed)");
        }
    }
    0
}

fn events_missing(path: &Path) -> bool {
    !path.exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::ApprovalOutcome;

    fn ev(t: i64, body: EventBody) -> RunEvent {
        RunEvent::new(t, body)
    }

    fn delta(t: i64, s: &str) -> RunEvent {
        ev(t, EventBody::MessageDelta { text: s.into() })
    }

    #[test]
    fn deltas_are_glued_and_tools_break_the_line() {
        let mut r = Renderer::new(1000);
        let mut out = String::new();
        for e in [
            delta(1100, "Hello "),
            delta(1200, "world"),
            ev(
                2000,
                EventBody::ToolStart {
                    id: "c1".into(),
                    kind: EventToolKind::Command,
                    command: Some("cargo test".into()),
                    path: None,
                    title: None,
                },
            ),
            ev(
                3000,
                EventBody::ToolEnd {
                    id: "c1".into(),
                    exit_code: Some(1),
                    duration_ms: 1000,
                    output_tail: "boom".into(),
                    ok: false,
                },
            ),
        ] {
            out.push_str(&r.push(&e));
        }
        assert_eq!(
            out,
            "[+0.1s] assistant: Hello world\n[+1.0s] > command: cargo test\n    <- failed, exit 1 (1 s)\n       boom\n"
        );
    }

    #[test]
    fn tool_args_and_approvals_render() {
        let mut r = Renderer::new(0);
        let a = r.push(&ev(
            0,
            EventBody::ToolInput {
                id: "x".into(),
                args: "{\"q\":1}".into(),
            },
        ));
        assert_eq!(a, "    args: {\"q\":1}\n");
        let b = r.push(&ev(
            500,
            EventBody::Approval {
                request: "git push".into(),
                decision: ApprovalOutcome::Blocked,
                mode: "ask".into(),
                reason: Some("blocklist".into()),
            },
        ));
        assert_eq!(b, "[+0.5s] ? approval blocked [ask]: git push (blocklist)\n");
    }

    #[test]
    fn long_output_keeps_the_last_lines() {
        let mut r = Renderer::new(0);
        let tail: String = (1..=20).map(|i| format!("l{i}\n")).collect();
        let s = r.push(&ev(
            0,
            EventBody::ToolEnd {
                id: "a".into(),
                exit_code: None,
                duration_ms: 0,
                output_tail: tail,
                ok: true,
            },
        ));
        assert!(s.contains("(12 earlier lines)") && s.contains("l20") && !s.contains("l12\n"));
    }

    #[test]
    fn latest_returns_the_last_n_and_the_total() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("r.events.jsonl");
        let text: String = (0..10)
            .map(|i| ev(i, EventBody::Status { status: format!("s{i}") }).to_line() + "\n")
            .collect();
        std::fs::write(&p, text).unwrap();
        let (evs, total) = latest(&p, 3);
        assert_eq!((evs.len(), total), (3, 10));
        assert_eq!(evs[0].t, 7);
        let (v, text) = latest_json(&p, 2);
        assert_eq!(v["total"], 10);
        assert_eq!(v["returned"], 2);
        assert!(text.contains("status: s9"));
        assert!(latest(&dir.path().join("none"), 5).0.is_empty());
    }

    #[test]
    fn follow_reads_only_whole_new_lines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("r.events.jsonl");
        let a = ev(1, EventBody::Status { status: "working".into() }).to_line();
        let b = ev(2, EventBody::Status { status: "done".into() }).to_line();
        std::fs::write(&p, format!("{a}\n{}", &b[..10])).unwrap();
        let (e1, off) = read_from(&p, 0);
        assert_eq!(e1.len(), 1);
        std::fs::write(&p, format!("{a}\n{b}\n")).unwrap();
        let (e2, off2) = read_from(&p, off);
        assert_eq!(e2.len(), 1);
        assert!(off2 > off);
        assert!(read_from(&p, off2).0.is_empty());
    }
}
