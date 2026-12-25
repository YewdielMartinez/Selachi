//! Window tests of the scheduled messages: the dialog, the one timer (driven by an injected
//! clock), delivery to a terminal, what happens to the messages that came due while the app was
//! closed, and the "Mensajes programados" list. Nothing here sends input to the OS: the
//! terminal under test is a tab whose shell never starts, so what "arrives" is its queued input.

use super::projects::{hint, rig_db};
use super::*;

use std::cell::Cell;
use std::path::PathBuf;
use std::time::Duration;

use store::{Destination, Schedule, ScheduleState, Schedules};
use ui_kit::testing;

use crate::terminal_tab::TerminalTab;

const T0: i64 = 1_800_000_000_000;
const MIN: i64 = 60_000;

thread_local! {
    /// The test's wall clock (gpui tests run on their own thread).
    static CLOCK: Cell<i64> = const { Cell::new(T0) };
}

fn test_now() -> i64 {
    CLOCK.with(Cell::get)
}

fn set_clock(ms: i64) {
    CLOCK.with(|c| c.set(ms));
}

/// A shell whose schedule list is `list` (what a previous run left in `scheduled.json`) and
/// whose scheduler reads the test clock.
fn rig_with(
    cx: &mut TestAppContext,
    list: Schedules,
) -> (Entity<AppShell>, &mut VisualTestContext) {
    cx.update(|cx| cx.set_global(ui_chat::ScheduleGlobal(list.clone())));
    let (shell, vcx) = rig_db(cx, None);
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.sched.now = test_now;
            // The rig builds the shell without `finish_startup`: run the scheduler's own part.
            s.init_scheduler(cx);
        });
    });
    (shell, vcx)
}

/// A terminal tab whose shell has not started (it is never painted): typing is queued.
fn add_terminal(shell: &Entity<AppShell>, vcx: &mut VisualTestContext) -> (TabId, u64) {
    let out = vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let theme = s.theme;
            let tab = cx.new(|cx| TerminalTab::new_deferred(theme, None, window, cx));
            let tab_id = tab.entity_id().as_u64();
            let handle = TabHandle::new(tab);
            let id = handle.id();
            s.push_tab(handle, Vec::new(), cx);
            (id, tab_id)
        })
    });
    vcx.run_until_parked();
    out
}

fn typed(shell: &Entity<AppShell>, vcx: &mut VisualTestContext, tab_id: u64) -> String {
    vcx.update(|_, cx| {
        let tab = shell.read(cx).terminal_tab(tab_id).expect("tab");
        String::from_utf8_lossy(&tab.read(cx).queued_input(cx)).into_owned()
    })
}

fn states(list: &Schedules) -> Vec<(u64, ScheduleState)> {
    list.lock()
        .schedules()
        .iter()
        .map(|s| (s.id, s.state))
        .collect()
}

fn armed(shell: &Entity<AppShell>, vcx: &mut VisualTestContext) -> bool {
    vcx.update(|_, cx| shell.read(cx).sched.armed())
}

/// Moves both clocks: the wall clock the scheduler reads and gpui's timers.
fn pass(vcx: &mut VisualTestContext, ms: i64) {
    set_clock(test_now() + ms);
    vcx.executor()
        .advance_clock(Duration::from_millis(ms as u64));
    vcx.run_until_parked();
}

fn on_chat(id: u64, thread: i64, at: i64, state: ScheduleState) -> Schedule {
    Schedule {
        state,
        ..Schedule::new(id, Destination::Chat { thread_id: thread }, "revisa", at, 0)
    }
}

fn on_terminal(tab_id: u64) -> Destination {
    Destination::Terminal { tab_id }
}

#[gpui::test]
fn files_reach_the_terminal_and_a_missing_one_waits_for_the_user(cx: &mut TestAppContext) {
    set_clock(T0);
    let dir = tempfile::tempdir().unwrap();
    let (here, gone) = (dir.path().join("mi log.txt"), dir.path().join("no.txt"));
    std::fs::write(&here, "x").unwrap();
    let list = Schedules::transient();
    let (shell, vcx) = rig_with(cx, list.clone());
    let (_, tab) = add_terminal(&shell, vcx);
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            let dest = || on_terminal(tab);
            s.schedule_message(dest(), "mira".into(), vec![here.clone()], T0 + MIN, cx);
            let both = vec![here.clone(), gone.clone()];
            s.schedule_message(dest(), "compara".into(), both, T0 + 2 * MIN, cx);
        })
    });
    pass(vcx, MIN);
    let first = format!("mira '{}'\r", here.display());
    assert_eq!(typed(&shell, vcx, tab), first);

    // One file is gone: nothing is sent on its own, and the hint says why.
    pass(vcx, MIN);
    assert_eq!(typed(&shell, vcx, tab), first);
    assert_eq!(states(&list)[1], (2, ScheduleState::Expired));
    let said = hint(&shell, vcx);
    assert!(said.contains("falta no.txt"), "{said}");

    // "Enviar ahora" sends it with what is left.
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.open_schedule_list(window, cx)));
    vcx.run_until_parked();
    testing::click_id(vcx, "sched-now-2");
    vcx.run_until_parked();
    assert_eq!(
        typed(&shell, vcx, tab),
        format!("{first}compara '{}'\r", here.display())
    );
}

#[gpui::test]
fn a_scheduled_terminal_message_is_typed_when_its_time_comes(cx: &mut TestAppContext) {
    set_clock(T0);
    let list = Schedules::transient();
    let (shell, vcx) = rig_with(cx, list.clone());
    let (_, tab) = add_terminal(&shell, vcx);

    assert!(!armed(&shell, vcx), "nothing pending, so no timer at all");
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.schedule_message(on_terminal(tab), "cargo test".into(), Vec::new(), T0 + 30 * MIN, cx)
        })
    });
    assert!(armed(&shell, vcx), "one timer for the next deadline");
    assert_eq!(states(&list), vec![(1, ScheduleState::Pending)]);

    // Not yet: 29 minutes in, the terminal has received nothing.
    for _ in 0..2 {
        pass(vcx, 10 * MIN);
    }
    pass(vcx, 9 * MIN);
    assert_eq!(typed(&shell, vcx, tab), "");
    assert_eq!(states(&list), vec![(1, ScheduleState::Pending)]);

    // At 30 minutes it is typed with its Enter, marked sent, and announced.
    pass(vcx, MIN);
    assert_eq!(typed(&shell, vcx, tab), "cargo test\r");
    assert_eq!(states(&list), vec![(1, ScheduleState::Sent)]);
    assert!(
        hint(&shell, vcx).starts_with("Mensaje programado enviado a la terminal"),
        "toast: {}",
        hint(&shell, vcx)
    );
    assert!(!armed(&shell, vcx), "idle again: no timer");

    // Nothing is sent twice.
    pass(vcx, 60 * MIN);
    assert_eq!(typed(&shell, vcx, tab), "cargo test\r");
}

#[gpui::test]
fn the_timer_follows_the_nearest_deadline(cx: &mut TestAppContext) {
    set_clock(T0);
    let (shell, vcx) = rig_with(cx, Schedules::transient());
    let (_, tab) = add_terminal(&shell, vcx);
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.schedule_message(on_terminal(tab), "tarde".into(), Vec::new(), T0 + 5 * MIN, cx);
            // Scheduled later but due first: the timer must be re-armed for it.
            s.schedule_message(on_terminal(tab), "pronto".into(), Vec::new(), T0 + 2 * MIN, cx);
        })
    });
    pass(vcx, 2 * MIN);
    assert_eq!(typed(&shell, vcx, tab), "pronto\r");
    assert!(armed(&shell, vcx), "the later one is still waiting");
    pass(vcx, 3 * MIN);
    assert_eq!(typed(&shell, vcx, tab), "pronto\rtarde\r");
}

#[gpui::test]
fn a_destination_that_is_gone_becomes_sin_destino_and_is_kept(cx: &mut TestAppContext) {
    set_clock(T0);
    let list = Schedules::transient();
    let (shell, vcx) = rig_with(cx, list.clone());
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            // A terminal tab that does not exist (closed before its time).
            s.schedule_message(on_terminal(424_242), "hola".into(), Vec::new(), T0 + MIN, cx)
        })
    });
    pass(vcx, MIN);
    assert_eq!(states(&list), vec![(1, ScheduleState::Orphan)]);
    assert!(
        hint(&shell, vcx).contains("ya no existe"),
        "{}",
        hint(&shell, vcx)
    );
    assert!(!armed(&shell, vcx));
}

#[gpui::test]
fn what_came_due_while_closed_is_never_sent_on_its_own(cx: &mut TestAppContext) {
    let now = store::now_ms();
    set_clock(now);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scheduled.json");
    let seeded = Schedules::open_at(&path).unwrap();
    {
        let mut f = seeded.lock();
        f.push(on_chat(1, 7, now - 60 * MIN, ScheduleState::Pending))
            .unwrap();
        f.push(on_chat(2, 7, now + 24 * 60 * MIN, ScheduleState::Pending))
            .unwrap();
        // A terminal one: the shell it pointed at died with the last run.
        f.push(Schedule::new(
            3,
            Destination::Terminal { tab_id: 5 },
            "ls",
            now + MIN,
            0,
        ))
        .unwrap();
        f.push(on_chat(4, 7, now - MIN, ScheduleState::Sent))
            .unwrap();
    }
    let (shell, vcx) = rig_with(cx, seeded);

    let after = Schedules::open_at(&path).unwrap();
    assert_eq!(
        states(&after),
        vec![
            (1, ScheduleState::Expired),
            (2, ScheduleState::Pending),
            (3, ScheduleState::Orphan),
        ],
        "vencido / pendiente / sin destino, the delivered one is gone, all saved"
    );
    assert!(
        hint(&shell, vcx).contains("venció mientras Selachi estaba cerrado"),
        "{}",
        hint(&shell, vcx)
    );
    let secondary = vcx.update(|_, cx| {
        shell
            .read(cx)
            .prompts
            .hint
            .as_ref()
            .and_then(|h| h.secondary.clone())
    });
    assert_eq!(
        secondary.map(|(l, _)| l.to_string()).as_deref(),
        Some("Descartar")
    );
    assert!(armed(&shell, vcx), "the future one has its timer");

    // Time passes with the app open: the expired one still waits for the user.
    pass(vcx, 30 * MIN);
    assert_eq!(states(&after_of(&path))[0], (1, ScheduleState::Expired));

    // "Descartar" drops it for good; the others stay.
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.discard_expired_schedules(cx)));
    assert_eq!(
        states(&after_of(&path)),
        vec![(2, ScheduleState::Pending), (3, ScheduleState::Orphan)]
    );
}

fn after_of(path: &std::path::Path) -> Schedules {
    Schedules::open_at(path).unwrap()
}

#[gpui::test]
fn sending_an_expired_message_to_a_missing_chat_keeps_it_as_sin_destino(cx: &mut TestAppContext) {
    let now = store::now_ms();
    let list = Schedules::transient();
    list.lock()
        .push(on_chat(1, 99, now - MIN, ScheduleState::Pending))
        .unwrap();
    let (shell, vcx) = rig_with(cx, list.clone());
    assert_eq!(states(&list), vec![(1, ScheduleState::Expired)]);
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.send_expired_schedules(cx)));
    assert_eq!(states(&list), vec![(1, ScheduleState::Orphan)]);
}

#[gpui::test]
fn the_dialog_schedules_edits_and_validates(cx: &mut TestAppContext) {
    set_clock(T0);
    let list = Schedules::transient();
    let (shell, vcx) = rig_with(cx, list.clone());
    let (_, tab) = add_terminal(&shell, vcx);
    let dest = Destination::Terminal { tab_id: tab };

    let open = |vcx: &mut VisualTestContext, editing: Option<u64>| {
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| match editing {
                None => s.open_schedule_dialog(dest.clone(), None, window, cx),
                Some(id) => s.edit_schedule(id, window, cx),
            })
        });
        vcx.run_until_parked();
    };
    let fill = |vcx: &mut VisualTestContext, message: &str, time: &str| {
        vcx.update(|_, cx| {
            let d = shell.read(cx).sched.dialog.as_ref().expect("dialog open");
            let (m, w) = (d.text.clone(), d.when.clone());
            m.update(cx, |f, cx| f.set_text(message, cx));
            w.update(cx, |w, cx| w.set_expr(time, cx));
        });
    };
    let submit = |vcx: &mut VisualTestContext| {
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.dialog_submit(window, cx)));
        vcx.run_until_parked();
    };
    let error = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            let d = shell.read(cx).sched.dialog.as_ref()?;
            d.error.or_else(|| d.when.read(cx).error(cx))
        })
    };

    // Empty message, then a time nobody understands: the dialog stays open and says why.
    open(vcx, None);
    fill(vcx, "", "en 1 h");
    submit(vcx);
    assert!(error(vcx).is_some_and(|e| e.contains("mensaje")));
    fill(vcx, "hola", "cuando puedas");
    submit(vcx);
    assert!(error(vcx).is_some_and(|e| e.contains("Hora no válida")));
    assert!(list.lock().schedules().is_empty());

    // Files alone would be a command in a terminal.
    let file = PathBuf::from("informe.pdf");
    fill(vcx, "", "en 1 h");
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.dialog_attach(vec![file.clone()], cx)));
    submit(vcx);
    assert!(error(vcx).is_some_and(|e| e.contains("mensaje")));

    // A good one closes the dialog and stores it with its files.
    fill(vcx, "hola", "en 1 h");
    submit(vcx);
    assert!(vcx.update(|_, cx| shell.read(cx).sched.dialog.is_none()));
    assert_eq!(
        list.lock().schedules()[0].at_ms,
        T0 + 60 * MIN,
        "one hour from the injected clock"
    );

    assert_eq!(list.lock().schedules()[0].attachments, std::slice::from_ref(&file));

    // Editing it keeps its id, starts from what it had and changes the message and the time.
    open(vcx, Some(1));
    let (files, at) = vcx.update(|_, cx| {
        let d = shell.read(cx).sched.dialog.as_ref().unwrap();
        (d.files.clone(), d.when.read(cx).at_ms(cx))
    });
    assert_eq!((files, at), (vec![file], Ok(T0 + 60 * MIN)));
    // The file never existed: without it the message can leave on its own.
    testing::click_id(vcx, "sched-file-0-remove");
    vcx.run_until_parked();
    let prefilled = vcx.update(|_, cx| {
        let d = shell.read(cx).sched.dialog.as_ref().unwrap();
        d.text.read(cx).text().to_string()
    });
    assert_eq!(prefilled, "hola");
    fill(vcx, "adiós", "en 5 min");
    submit(vcx);
    let all = list.lock().schedules().to_vec();
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].id, all[0].text.as_str(), all[0].at_ms),
        (1, "adiós", T0 + 5 * MIN)
    );

    // The edited time is the one the timer honours.
    pass(vcx, 5 * MIN);
    assert_eq!(typed(&shell, vcx, tab), "adiós\r");
}

#[gpui::test]
fn the_list_shows_pending_messages_and_cancels_them(cx: &mut TestAppContext) {
    set_clock(T0);
    let list = Schedules::transient();
    let (shell, vcx) = rig_with(cx, list.clone());
    let (_, tab) = add_terminal(&shell, vcx);
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.schedule_message(on_terminal(tab), "uno".into(), Vec::new(), T0 + 10 * MIN, cx);
            s.schedule_message(on_terminal(tab), "dos".into(), Vec::new(), T0 + 20 * MIN, cx);
        })
    });
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.open_schedule_list(window, cx)));
    vcx.run_until_parked();

    for id in ["sched-row-1", "sched-row-2"] {
        assert!(testing::bounds_of(vcx, id).is_some(), "{id} is listed");
    }
    for id in ["sched-edit-1", "sched-now-1", "sched-cancel-1"] {
        assert!(
            testing::bounds_of(vcx, id).is_some(),
            "{id} is a button of the row"
        );
    }

    // "Cancelar" removes it and the timer moves on to the other.
    testing::click_id(vcx, "sched-cancel-1");
    vcx.run_until_parked();
    assert_eq!(states(&list), vec![(2, ScheduleState::Pending)]);
    // (gpui never clears the test bounds of an element that left the frame: absence is checked
    // on the list itself)
    assert!(testing::bounds_of(vcx, "sched-row-2").is_some());
    pass(vcx, 20 * MIN);
    assert_eq!(
        typed(&shell, vcx, tab),
        "dos\r",
        "only the surviving one was typed"
    );

    // "Enviar ahora" on a new one delivers immediately.
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.schedule_message(on_terminal(tab), "ya".into(), Vec::new(), T0 + 600 * MIN, cx)
        })
    });
    vcx.run_until_parked();
    testing::click_id(vcx, "sched-now-3");
    vcx.run_until_parked();
    assert_eq!(typed(&shell, vcx, tab), "dos\rya\r");
}
