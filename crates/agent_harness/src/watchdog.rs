//! Loop watchdog: notices when a delegated agent is going in circles (PLAN section 4).
//!
//! It is **pure**: [`Watchdog::observe`] takes one event of the run's events log at a time and
//! returns at most one [`LoopAlert`]. No I/O, no threads, no timers, so a run that never loops pays
//! only the cost of a few hash lookups per event. The memory is bounded by [`MAX_SIGNATURES`].
//!
//! Three signals, each fired **once per signature** in a run:
//!
//! | signal | what it watches | threshold |
//! |---|---|---|
//! | `command_failing` | the same shell command failing (whitespace normalized) | [`COMMAND_FAILURES`] |
//! | `tool_repeated` | the identical tool call (same kind and command / path / title; reads have their own signal) | [`TOOL_REPEATS`] |
//! | `file_read_repeated` | the same file read, with no edit of it in between | [`FILE_READS`] |
//!
//! The run decides what to do with an alert: write a `loop_detected` event, and with
//! `[delegation] loop_action = "stop"` also cancel the run (`run.rs`). `off` never creates the
//! watchdog at all.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::events::{EventBody, EventToolKind, RunEvent};

/// How many times the same shell command may fail before it counts as a loop.
pub const COMMAND_FAILURES: u32 = 3;
/// How many times the identical tool call may repeat before it counts as a loop.
pub const TOOL_REPEATS: u32 = 5;
/// How many times the same file may be read, with no edit of it in between, before it counts as a loop.
pub const FILE_READS: u32 = 8;
/// Upper bound on tracked signatures: memory stays O(1) however long the run is.
pub const MAX_SIGNATURES: usize = 512;
/// Longest `detail` kept in an alert (characters).
pub const MAX_DETAIL_CHARS: usize = 200;

/// What `[delegation] loop_action` asks the harness to do when a loop is detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopAction {
    /// Write the event and let the run continue (default).
    #[default]
    Warn,
    /// Write the event and cancel the run.
    Stop,
    /// Do not watch at all (the watchdog is never created).
    Off,
}

impl LoopAction {
    pub const ALL: [LoopAction; 3] = [LoopAction::Warn, LoopAction::Stop, LoopAction::Off];

    /// Accepts `warn`, `stop`, `off` (case-insensitive); `off`/`none` also turn it off.
    pub fn parse(s: &str) -> Option<LoopAction> {
        match s.trim().to_ascii_lowercase().as_str() {
            "warn" | "warning" => Some(LoopAction::Warn),
            "stop" | "cancel" => Some(LoopAction::Stop),
            "off" | "none" | "disabled" => Some(LoopAction::Off),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LoopAction::Warn => "warn",
            LoopAction::Stop => "stop",
            LoopAction::Off => "off",
        }
    }
}

impl fmt::Display for LoopAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for LoopAction {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        LoopAction::parse(&s).ok_or_else(|| {
            serde::de::Error::custom(format!("unknown loop_action {s:?} (warn, stop or off)"))
        })
    }
}

/// Which loop was detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoopKind {
    CommandFailing,
    ToolRepeated,
    FileReadRepeated,
}

impl LoopKind {
    /// The `kind` written in the `loop_detected` event.
    pub fn as_str(self) -> &'static str {
        match self {
            LoopKind::CommandFailing => "command_failing",
            LoopKind::ToolRepeated => "tool_repeated",
            LoopKind::FileReadRepeated => "file_read_repeated",
        }
    }
}

impl fmt::Display for LoopKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One detected loop (already deduplicated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopAlert {
    pub kind: LoopKind,
    /// What looped, as a short sentence for the event, the notes and the cancel reason.
    pub detail: String,
    /// How many times the signal was seen when it fired.
    pub count: u32,
}

#[derive(Debug, Default, Clone, Copy)]
struct Counter {
    n: u32,
}

/// Watches one run's events. See the module docs.
#[derive(Debug, Default)]
pub struct Watchdog {
    counters: HashMap<String, Counter>,
    /// Keys of `counters`, in insertion order (bounded, evicted oldest first).
    order: VecDeque<String>,
    /// Signatures already alerted (each signal fires once per signature).
    emitted: HashSet<String>,
    emitted_order: VecDeque<String>,
    /// Tool call id -> normalized command, until its `tool_end`.
    commands: HashMap<String, String>,
    command_ids: VecDeque<String>,
}

impl Watchdog {
    pub fn new() -> Watchdog {
        Watchdog::default()
    }

    /// Feed one event. `Some(alert)` the first time a signal crosses its threshold; `None` otherwise.
    pub fn observe(&mut self, ev: &RunEvent) -> Option<LoopAlert> {
        match &ev.body {
            EventBody::ToolStart {
                id,
                kind,
                command,
                path,
                title,
            } => self.on_tool_start(
                id,
                *kind,
                command.as_deref(),
                path.as_deref(),
                title.as_deref(),
            ),
            EventBody::ToolEnd {
                id, exit_code, ok, ..
            } => {
                let failed = !*ok || exit_code.is_some_and(|c| c != 0);
                let command = self.forget_command(id);
                if failed {
                    let command = command?;
                    let key = format!("cmd:{command}");
                    let n = self.bump(&key);
                    if n >= COMMAND_FAILURES && self.mark(&key) {
                        return Some(LoopAlert {
                            kind: LoopKind::CommandFailing,
                            detail: cap(&format!("el comando «{command}» falló {n} veces")),
                            count: n,
                        });
                    }
                }
                None
            }
            EventBody::FileEdit { path, .. } => {
                // An edit of the file starts its read count over (but the alert, if it already
                // fired, stays fired: one per signature per run).
                self.reset(&format!("read:{}", path.to_ascii_lowercase()));
                None
            }
            _ => None,
        }
    }

    fn on_tool_start(
        &mut self,
        id: &str,
        kind: EventToolKind,
        command: Option<&str>,
        path: Option<&str>,
        title: Option<&str>,
    ) -> Option<LoopAlert> {
        let normalized = command.map(normalize_command);
        if kind == EventToolKind::Command {
            if let Some(cmd) = normalized.as_deref() {
                if !cmd.is_empty() {
                    self.remember_command(id, cmd);
                }
            }
        }

        let label = match kind {
            EventToolKind::Command => normalized.clone().unwrap_or_default(),
            EventToolKind::Edit | EventToolKind::Read => path.unwrap_or_default().to_string(),
            EventToolKind::Other => title.unwrap_or_default().to_string(),
        };
        // Reads have their own, longer signal (below): the same file 8 times with no edit. Counting
        // them here too would alert a plain read-heavy loop at 5, before the read signal can fire.
        if kind != EventToolKind::Read {
            let signature = format!("{}:{label}", kind_name(kind));
            let tool_key = format!("tool:{signature}");
            let n = self.bump(&tool_key);
            if n >= TOOL_REPEATS && self.mark(&tool_key) {
                return Some(LoopAlert {
                    kind: LoopKind::ToolRepeated,
                    detail: cap(&format!(
                        "la herramienta «{signature}» se llamó {n} veces igual"
                    )),
                    count: n,
                });
            }
        }

        if kind == EventToolKind::Read {
            let path = path?;
            let read_key = format!("read:{}", path.to_ascii_lowercase());
            let n = self.bump(&read_key);
            if n >= FILE_READS && self.mark(&read_key) {
                return Some(LoopAlert {
                    kind: LoopKind::FileReadRepeated,
                    detail: cap(&format!(
                        "el archivo «{path}» se leyó {n} veces sin editarlo"
                    )),
                    count: n,
                });
            }
        }
        None
    }

    fn remember_command(&mut self, id: &str, command: &str) {
        if self
            .commands
            .insert(id.to_string(), command.to_string())
            .is_none()
        {
            self.command_ids.push_back(id.to_string());
            if self.command_ids.len() > MAX_SIGNATURES {
                if let Some(old) = self.command_ids.pop_front() {
                    self.commands.remove(&old);
                }
            }
        }
    }

    fn forget_command(&mut self, id: &str) -> Option<String> {
        let out = self.commands.remove(id);
        if out.is_some() {
            self.command_ids.retain(|k| k != id);
        }
        out
    }

    /// Increments `key` (inserting it, evicting the oldest signature when full) and returns the count.
    fn bump(&mut self, key: &str) -> u32 {
        if !self.counters.contains_key(key) {
            self.order.push_back(key.to_string());
            while self.counters.len() >= MAX_SIGNATURES {
                let Some(old) = self.order.pop_front() else {
                    break;
                };
                self.counters.remove(&old);
            }
        }
        let c = self.counters.entry(key.to_string()).or_default();
        c.n = c.n.saturating_add(1);
        c.n
    }

    /// Forgets one signature's count (an edit of the file); its alert, if fired, stays fired.
    fn reset(&mut self, key: &str) {
        if self.counters.remove(key).is_some() {
            self.order.retain(|k| k != key);
        }
    }

    /// `true` the first time `key` is marked; keeps the alert set bounded too.
    fn mark(&mut self, key: &str) -> bool {
        if !self.emitted.insert(key.to_string()) {
            return false;
        }
        self.emitted_order.push_back(key.to_string());
        if self.emitted_order.len() > MAX_SIGNATURES {
            if let Some(old) = self.emitted_order.pop_front() {
                self.emitted.remove(&old);
            }
        }
        true
    }
}

fn kind_name(kind: EventToolKind) -> &'static str {
    match kind {
        EventToolKind::Command => "command",
        EventToolKind::Edit => "edit",
        EventToolKind::Read => "read",
        EventToolKind::Other => "other",
    }
}

/// Runs of whitespace become one space and the ends are trimmed.
pub fn normalize_command(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cap(text: &str) -> String {
    if text.chars().count() <= MAX_DETAIL_CHARS {
        return text.to_string();
    }
    let mut s: String = text.chars().take(MAX_DETAIL_CHARS).collect();
    s.push('…');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(id: &str, kind: EventToolKind, command: Option<&str>, path: Option<&str>) -> RunEvent {
        RunEvent::new(
            0,
            EventBody::ToolStart {
                id: id.into(),
                kind,
                command: command.map(str::to_string),
                path: path.map(str::to_string),
                title: None,
            },
        )
    }

    fn end(id: &str, ok: bool, exit: Option<i64>) -> RunEvent {
        RunEvent::new(
            1,
            EventBody::ToolEnd {
                id: id.into(),
                exit_code: exit,
                duration_ms: 1,
                output_tail: String::new(),
                ok,
            },
        )
    }

    #[test]
    fn whitespace_is_normalized() {
        assert_eq!(
            normalize_command("  cargo   test -p  x "),
            "cargo test -p x"
        );
    }

    #[test]
    fn loop_action_parses() {
        assert_eq!(LoopAction::default(), LoopAction::Warn);
        assert_eq!(LoopAction::parse("STOP"), Some(LoopAction::Stop));
        assert_eq!(LoopAction::parse("off"), Some(LoopAction::Off));
        assert_eq!(LoopAction::parse("yolo"), None);
    }

    #[test]
    fn a_failing_command_alerts_once_after_three_normalized_failures() {
        let mut w = Watchdog::new();
        for i in 0..2 {
            let id = format!("c{i}");
            assert!(w
                .observe(&start(
                    &id,
                    EventToolKind::Command,
                    Some("cargo  test"),
                    None
                ))
                .is_none());
            assert!(w.observe(&end(&id, false, Some(1))).is_none());
        }
        let id = "c2";
        let _ = w.observe(&start(id, EventToolKind::Command, Some("cargo test"), None));
        let alert = w
            .observe(&end(id, false, None))
            .expect("third failure alerts");
        assert_eq!(alert.kind, LoopKind::CommandFailing);
        assert_eq!(alert.count, 3);
        // the same signature never fires again
        let _ = w.observe(&start(
            "c3",
            EventToolKind::Command,
            Some("cargo test"),
            None,
        ));
        assert!(w.observe(&end("c3", false, Some(2))).is_none());
    }

    #[test]
    fn the_identical_tool_call_alerts_once_after_five() {
        let mut w = Watchdog::new();
        for i in 0..4 {
            assert!(w
                .observe(&start(
                    &format!("g{i}"),
                    EventToolKind::Command,
                    Some("rg foo"),
                    None
                ))
                .is_none());
        }
        let alert = w
            .observe(&start("g4", EventToolKind::Command, Some("rg   foo"), None))
            .unwrap();
        assert_eq!((alert.kind, alert.count), (LoopKind::ToolRepeated, 5));
        assert!(w
            .observe(&start("g5", EventToolKind::Command, Some("rg foo"), None))
            .is_none());
        // a different command is a different signature
        assert!(w
            .observe(&start("g6", EventToolKind::Command, Some("rg bar"), None))
            .is_none());
    }

    #[test]
    fn reading_the_same_file_eight_times_alerts_unless_edited() {
        let mut w = Watchdog::new();
        for i in 0..7 {
            assert!(w
                .observe(&start(
                    &format!("r{i}"),
                    EventToolKind::Read,
                    None,
                    Some("src/a.rs")
                ))
                .is_none());
        }
        let alert = w
            .observe(&start("r7", EventToolKind::Read, None, Some("src/a.rs")))
            .unwrap();
        assert_eq!((alert.kind, alert.count), (LoopKind::FileReadRepeated, 8));
        // once fired it stays fired, even after an edit
        let edit = RunEvent::new(
            2,
            EventBody::FileEdit {
                path: "src/a.rs".into(),
                added: 1,
                removed: 0,
            },
        );
        assert!(w.observe(&edit).is_none());
        assert!(w
            .observe(&start("r8", EventToolKind::Read, None, Some("src/a.rs")))
            .is_none());
    }

    #[test]
    fn an_edit_resets_the_read_count() {
        let mut w = Watchdog::new();
        for i in 0..7 {
            assert!(w
                .observe(&start(
                    &format!("r{i}"),
                    EventToolKind::Read,
                    None,
                    Some("a.txt")
                ))
                .is_none());
        }
        let edit = RunEvent::new(
            3,
            EventBody::FileEdit {
                path: "a.txt".into(),
                added: 1,
                removed: 0,
            },
        );
        assert!(w.observe(&edit).is_none());
        for i in 0..3 {
            assert!(w
                .observe(&start(
                    &format!("s{i}"),
                    EventToolKind::Read,
                    None,
                    Some("a.txt")
                ))
                .is_none());
        }
    }
}
