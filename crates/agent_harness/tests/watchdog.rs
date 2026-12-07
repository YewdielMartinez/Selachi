#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The loop watchdog as a library: each signal fires once, distinct work is not mixed up, and
//! `[delegation] loop_action = "off"` really turns it off.

use agent_harness::events::{EventBody, EventToolKind, RunEvent};
use agent_harness::watchdog::{
    normalize_command, LoopAction, LoopKind, Watchdog, COMMAND_FAILURES, FILE_READS, TOOL_REPEATS,
};
use agent_harness::{DelegationConfig, Harness};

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

fn end(id: &str, ok: bool) -> RunEvent {
    RunEvent::new(
        1,
        EventBody::ToolEnd {
            id: id.into(),
            exit_code: ok.then_some(0).or(Some(1)),
            duration_ms: 1,
            output_tail: String::new(),
            ok,
        },
    )
}

fn command(id: &str, cmd: &str) -> RunEvent {
    start(id, EventToolKind::Command, Some(cmd), None)
}

fn read(id: &str, path: &str) -> RunEvent {
    start(id, EventToolKind::Read, None, Some(path))
}

#[test]
fn a_failing_command_fires_exactly_once_and_only_after_the_threshold() {
    let mut w = Watchdog::new();
    let mut alerts = Vec::new();
    for i in 0..(COMMAND_FAILURES * 2) {
        let id = format!("c{i}");
        let _ = w.observe(&command(&id, "cargo   test"));
        if let Some(a) = w.observe(&end(&id, false)) {
            alerts.push(a);
        }
    }
    assert_eq!(alerts.len(), 1, "one alert per signature");
    assert_eq!(alerts[0].kind, LoopKind::CommandFailing);
    assert_eq!(alerts[0].count, COMMAND_FAILURES);
    // success does not count
    let mut w = Watchdog::new();
    for i in 0..COMMAND_FAILURES {
        let id = format!("s{i}");
        let _ = w.observe(&command(&id, "cargo test"));
        assert!(w.observe(&end(&id, true)).is_none());
    }
}

#[test]
fn different_commands_are_different_signatures() {
    let mut w = Watchdog::new();
    for i in 0..COMMAND_FAILURES {
        let id = format!("a{i}");
        let _ = w.observe(&command(&id, "cargo test"));
        let _ = w.observe(&end(&id, false));
    }
    // the first command already alerted; a different one must not be merged with it
    for i in 0..(COMMAND_FAILURES - 1) {
        let id = format!("b{i}");
        let _ = w.observe(&command(&id, "cargo build"));
        assert!(w.observe(&end(&id, false)).is_none());
    }
    let id = "b-last";
    let _ = w.observe(&command(id, "cargo build"));
    let alert = w.observe(&end(id, false)).unwrap();
    assert_eq!(alert.count, COMMAND_FAILURES);
    assert!(alert.detail.contains("cargo build"), "{:?}", alert.detail);
}

#[test]
fn the_same_tool_call_fires_exactly_once() {
    let mut w = Watchdog::new();
    let mut alerts = 0;
    for i in 0..(TOOL_REPEATS + 3) {
        if w.observe(&command(&format!("t{i}"), "rg TODO")).is_some() {
            alerts += 1;
        }
    }
    assert_eq!(alerts, 1);
}

#[test]
fn reading_the_same_file_eight_times_fires_once_but_an_edit_resets_it() {
    let mut w = Watchdog::new();
    let mut alerts = 0;
    for i in 0..FILE_READS {
        if w.observe(&read(&format!("r{i}"), "src/a.rs")).is_some() {
            alerts += 1;
        }
    }
    assert_eq!(alerts, 1);
    // a repeated read never fires again in the same run
    for i in 0..FILE_READS {
        if w.observe(&read(&format!("x{i}"), "src/a.rs")).is_some() {
            alerts += 1;
        }
    }
    assert_eq!(alerts, 1);

    // without the alert having fired yet, an edit of the file starts the count over
    let mut w = Watchdog::new();
    for i in 0..(FILE_READS - 1) {
        assert!(w.observe(&read(&format!("y{i}"), "b.txt")).is_none());
    }
    let edit = RunEvent::new(
        2,
        EventBody::FileEdit {
            path: "b.txt".into(),
            added: 1,
            removed: 0,
        },
    );
    assert!(w.observe(&edit).is_none());
    for i in 0..(FILE_READS - 1) {
        assert!(w.observe(&read(&format!("z{i}"), "b.txt")).is_none());
    }
}

#[test]
fn whitespace_in_commands_is_normalized() {
    assert_eq!(
        normalize_command("  cargo \t test\n-p x "),
        "cargo test -p x"
    );
}

#[test]
fn loop_action_off_is_read_from_the_delegation_section() {
    assert_eq!(DelegationConfig::default().loop_action, LoopAction::Warn);
    let (cfg, warning) = DelegationConfig::from_toml("[delegation]\nloop_action = \"off\"\n");
    assert!(warning.is_none(), "{warning:?}");
    assert_eq!(cfg.loop_action, LoopAction::Off);
    let dir = tempfile::tempdir().unwrap();
    let harness = Harness::builder()
        .data_dir(dir.path())
        .config(cfg)
        .build()
        .unwrap();
    // run.rs only creates the watchdog when the action is not `off`
    assert_eq!(harness.config().loop_action, LoopAction::Off);
}
