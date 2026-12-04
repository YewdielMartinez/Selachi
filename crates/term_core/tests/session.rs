//! Integration tests that spawn real shells through ConPTY.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use term_core::{
    Palette, Rgb8, Session, SessionConfig, SessionEvent, default_shell, install_pwsh_integration,
    pwsh_integration_args,
};

fn config(program: &str, args: &[&str]) -> SessionConfig {
    SessionConfig {
        program: program.to_string(),
        args: args.iter().map(|s| s.to_string()).collect(),
        cwd: None,
        cols: 80,
        rows: 24,
        cell_width: 8,
        cell_height: 16,
        palette: Palette::default(),
        scrollback: 1000,
    }
}

/// Polls snapshots until some line contains `needle` (max 10 s).
fn wait_for(session: &Session, needle: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let snap = session.snapshot();
        if (0..snap.rows).any(|r| snap.line_text(r).contains(needle)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The byte Ctrl+C sends (0x03) interrupts a running program through ConPTY: this is what the
/// terminal view relies on when Ctrl+C is pressed without a selection.
#[test]
fn ctrl_c_byte_interrupts_a_running_program() {
    let (session, _rx) = Session::spawn(config("cmd.exe", &[])).expect("spawn cmd");
    assert!(wait_for(&session, ">"), "{}", session.snapshot().text());
    session.write(&b"ping -n 60 127.0.0.1\r"[..]);
    assert!(
        wait_for(&session, "TTL="),
        "ping did not start:\n{}",
        session.snapshot().text()
    );
    session.write(&[0x03u8][..]);
    assert!(
        wait_for(&session, "^C"),
        "ping was not interrupted:\n{}",
        session.snapshot().text()
    );
}

#[test]
fn ctrl_c_byte_interrupts_a_running_pwsh_command() {
    // (a runner that ignores Ctrl+C must not make the shell ignore it: see conpty.rs)
    let (session, _rx) =
        Session::spawn(config("pwsh.exe", &["-NoLogo", "-NoProfile"])).expect("spawn pwsh");
    assert!(wait_for(&session, ">"), "{}", session.snapshot().text());
    session.write(&b"ping -n 60 127.0.0.1\r"[..]);
    assert!(
        wait_for(&session, "TTL="),
        "ping did not start:\n{}",
        session.snapshot().text()
    );
    session.write(&[0x03u8][..]);
    std::thread::sleep(Duration::from_secs(2));
    session.write(&b"echo back-$((1+1))\r"[..]);
    assert!(
        wait_for(&session, "back-2"),
        "the prompt did not come back after ^C:\n{}",
        session.snapshot().text()
    );
}

#[test]
fn cmd_echo_shows_output() {
    let (session, mut rx) =
        Session::spawn(config("cmd.exe", &["/c", "echo", "selachi-ok"])).expect("spawn cmd");
    assert!(
        wait_for(&session, "selachi-ok"),
        "output not found:\n{}",
        session.snapshot().text()
    );
    assert!(session.pid().is_some());

    // The child exits right away; an Exit event must arrive (Wakeups may precede it).
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut exited = false;
    while Instant::now() < deadline && !exited {
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, SessionEvent::Exit) {
                exited = true;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(exited, "no Exit event");
}

#[test]
fn powershell_interactive_roundtrip() {
    let (program, _) = default_shell();
    let (session, _rx) =
        Session::spawn(config(&program, &["-NoLogo", "-NoProfile"])).expect("spawn powershell");
    // Computed output so that the typed command line cannot match by itself.
    session.write(&b"Write-Output \"selachi-$((20+22))\"\r"[..]);
    assert!(
        wait_for(&session, "selachi-42"),
        "output not found:\n{}",
        session.snapshot().text()
    );
}

#[test]
fn resize_updates_grid_and_keeps_working() {
    let (session, _rx) = Session::spawn(config("cmd.exe", &[])).expect("spawn cmd");
    assert!(
        wait_for(&session, ">"),
        "no prompt:\n{}",
        session.snapshot().text()
    );
    let snap = session.snapshot();
    assert_eq!((snap.cols, snap.rows), (80, 24));

    session.resize(100, 30, 8, 16);
    let snap = session.snapshot();
    assert_eq!((snap.cols, snap.rows), (100, 30));
    assert_eq!(snap.lines.len(), 30);
    assert!(snap.lines.iter().all(|l| l.len() == 100));

    // Unchanged resize is a no-op.
    session.resize(100, 30, 8, 16);
    assert_eq!(session.snapshot().cols, 100);

    session.write(&b"echo selachi-resized\r\n"[..]);
    assert!(
        wait_for(&session, "selachi-resized"),
        "output not found:\n{}",
        session.snapshot().text()
    );
}

#[test]
fn wakeup_is_coalesced_until_snapshot() {
    let (session, mut rx) = Session::spawn(config("cmd.exe", &[])).expect("spawn cmd");
    assert!(wait_for(&session, ">"));
    // Drain whatever accumulated, then re-arm.
    while rx.try_recv().is_ok() {}
    let _ = session.snapshot();
    session.write(&b"echo a\r\n"[..]);
    session.write(&b"echo b\r\n"[..]);
    std::thread::sleep(Duration::from_millis(800));
    let wakeups = std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|e| matches!(e, SessionEvent::Wakeup))
        .count();
    assert_eq!(
        wakeups, 1,
        "wakeups must coalesce until snapshot() is called"
    );
}

#[test]
fn set_palette_restyles_the_next_snapshot() {
    let (session, _rx) = Session::spawn(config("cmd.exe", &[])).expect("spawn cmd");
    assert!(wait_for(&session, ">"));
    let before = session.snapshot();
    assert_eq!(before.lines[0][0].bg, Palette::default().background);

    let light = Palette {
        background: Rgb8::new(0xff, 0xff, 0xff),
        foreground: Rgb8::new(0x10, 0x10, 0x10),
        ..Palette::default()
    };
    session.set_palette(light.clone());
    let after = session.snapshot();
    assert_eq!(after.lines[0][0].bg, light.background);
    assert_ne!(
        before.row_hash[0], after.row_hash[0],
        "row cache key must change with the palette"
    );
    let text_cell = after.lines[0]
        .iter()
        .find(|c| c.ch != ' ')
        .expect("prompt text");
    assert_eq!(text_cell.fg, light.foreground);
}

/// Waits for an event matching `pick` (max 15 s), ignoring the others.
fn wait_event<T>(
    rx: &mut futures::channel::mpsc::UnboundedReceiver<SessionEvent>,
    mut pick: impl FnMut(SessionEvent) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        while let Ok(ev) = rx.try_recv() {
            if let Some(v) = pick(ev) {
                return Some(v);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

#[test]
fn osc7_and_osc133_survive_conpty() {
    let (program, _) = default_shell();
    let script = "[Console]::Write([char]27 + ']7;file://PC/C:/Windows/System32' + [char]7 + [char]27 + ']133;D;5' + [char]7)";
    let (session, mut rx) = Session::spawn(config(
        &program,
        &["-NoLogo", "-NoProfile", "-Command", script],
    ))
    .expect("spawn powershell");
    let cwd = wait_event(&mut rx, |e| match e {
        SessionEvent::Cwd(p) => Some(p),
        _ => None,
    });
    assert_eq!(
        cwd.as_deref(),
        Some(std::path::Path::new(r"C:\Windows\System32"))
    );
    let code = wait_event(&mut rx, |e| match e {
        SessionEvent::CommandFinished { exit_code } => Some(exit_code),
        _ => None,
    });
    assert_eq!(code, Some(Some(5)));
    drop(session);
}

fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    let norm = |p: &std::path::Path| {
        p.to_string_lossy()
            .to_lowercase()
            .trim_end_matches(['\\', '/'])
            .to_string()
    };
    norm(a) == norm(b)
}

#[test]
fn shell_integration_reports_cwd_and_exit_codes() {
    let (program, _) = default_shell();
    let script = install_pwsh_integration().expect("write integration script");
    // -NoProfile keeps the test independent of the user's profile.
    let mut args = pwsh_integration_args(&script);
    args.insert(1, "-NoProfile".to_string());
    let mut cfg = config(&program, &[]);
    cfg.args = args;
    let (session, mut rx) = Session::spawn(cfg).expect("spawn integrated shell");

    // The first prompt reports the starting directory.
    assert!(wait_event(&mut rx, |e| matches!(e, SessionEvent::Cwd(_)).then_some(())).is_some());

    session.write(&b"cd $env:TEMP\r"[..]);
    let temp = std::env::temp_dir();
    let reached = wait_event(&mut rx, |e| match e {
        SessionEvent::Cwd(p) if same_dir(&p, &temp) => Some(()),
        _ => None,
    });
    assert!(
        reached.is_some(),
        "no Cwd for TEMP:\n{}",
        session.snapshot().text()
    );

    session.write(&b"cmd /c exit 3\r"[..]);
    let code = wait_event(&mut rx, |e| match e {
        SessionEvent::CommandFinished { exit_code } => Some(exit_code),
        _ => None,
    });
    assert_eq!(
        code,
        Some(Some(3)),
        "screen:\n{}",
        session.snapshot().text()
    );

    session.write(&b"Write-Output ok-$((1+1))\r"[..]);
    let code = wait_event(&mut rx, |e| match e {
        SessionEvent::CommandFinished { exit_code } => Some(exit_code),
        _ => None,
    });
    assert_eq!(code, Some(Some(0)));
    assert!(wait_for(&session, "ok-2"));
}

#[test]
fn shell_integration_chains_an_existing_prompt() {
    let (program, _) = default_shell();
    let script = install_pwsh_integration().expect("write integration script");
    let mut args = pwsh_integration_args(&script);
    args.insert(1, "-NoProfile".to_string());
    // Simulates a profile that defines its own prompt before the integration loads.
    let load = args.pop().expect("command");
    args.push(format!(
        "function global:prompt {{ 'custom-prompt> ' }}; {load}"
    ));
    let mut cfg = config(&program, &[]);
    cfg.args = args;
    let (session, mut rx) = Session::spawn(cfg).expect("spawn integrated shell");
    assert!(wait_event(&mut rx, |e| matches!(e, SessionEvent::Cwd(_)).then_some(())).is_some());
    assert!(
        wait_for(&session, "custom-prompt>"),
        "screen:\n{}",
        session.snapshot().text()
    );
}

#[test]
fn parent_env_has_tab_and_default_permission() {
    let env = term_core::parent_env(7_u64, "");
    assert_eq!(
        env,
        vec![
            ("SELACHI_PARENT_TAB".to_string(), "7".to_string()),
            ("SELACHI_PARENT_PERMISSION".to_string(), "ask".to_string()),
        ]
    );
    let env = term_core::parent_env("tab-9", " accept-edits ");
    assert_eq!(env[0].1, "tab-9");
    assert_eq!(env[1].1, "accept-edits");
}

#[test]
fn with_parent_tab_reaches_spawn_options_and_replaces_old_values() {
    let options = term_core::SpawnOptions::default()
        .with_env("FOO", "bar")
        .with_env(term_core::ENV_PARENT_TAB, "old")
        .with_parent_tab(12_u64, "read-only");
    let get = |k: &str| {
        options
            .env
            .iter()
            .filter(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(get("FOO"), ["bar"]);
    assert_eq!(get("SELACHI_PARENT_TAB"), ["12"]);
    assert_eq!(get("SELACHI_PARENT_PERMISSION"), ["read-only"]);
}

#[test]
fn spawned_shell_sees_parent_tab_env() {
    let options = term_core::SpawnOptions::default().with_parent_tab(42_u64, "ask");
    let (session, _rx) =
        Session::spawn_with_options(config("cmd.exe", &[]), options).expect("spawn cmd");
    // Interactive `cmd` (not `/c`): the listing stays on screen after the command ends.
    session.write(&b"set SELACHI_\r"[..]);
    assert!(
        wait_for(&session, "SELACHI_PARENT_TAB=42"),
        "tab env missing:\n{}",
        session.snapshot().text()
    );
    assert!(
        wait_for(&session, "SELACHI_PARENT_PERMISSION=ask"),
        "permission env missing:\n{}",
        session.snapshot().text()
    );
}

#[test]
fn selection_text_returns_what_was_selected() {
    let (session, _rx) =
        Session::spawn(config("cmd.exe", &["/c", "echo", "selachi-pick"])).expect("spawn cmd");
    assert!(wait_for(&session, "selachi-pick"));
    let snap = session.snapshot();
    let row = (0..snap.rows)
        .find(|r| snap.line_text(*r).contains("selachi-pick"))
        .expect("row");
    let col = snap.line_text(row).find("selachi-pick").expect("col");
    assert_eq!(session.selection_text(), None, "nothing selected yet");
    session.selection_start(row, col, false);
    assert_eq!(session.selection_text(), None, "a click selects nothing");
    session.selection_update(row, col + "selachi".len() - 1, true);
    assert_eq!(session.selection_text().as_deref(), Some("selachi"));
    let snap = session.snapshot();
    assert_eq!(
        snap.selection.and_then(|s| s.cols_in(row, snap.cols)),
        Some(col..col + 7)
    );
    session.selection_clear();
    assert_eq!(session.selection_text(), None);
    assert!(session.snapshot().selection.is_none());
}
