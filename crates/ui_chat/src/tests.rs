//! Window-level tests: a real `ChatStore` (temp database) with the fake agent, real gpui test
//! windows. Pure logic has its own tests next to it (`rows`, `thread_list`, `mentions`...).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agents_driver::{AgentEvent, AgentKind, AgentStatus, PermissionMode};
use chat_core::{ApprovalDecision, ChatStore, ThreadSpec, ThreadStatus};
use gpui::{AppContext, Entity, TestAppContext, VisualTestContext};
use theme::Theme;

use crate::chat_view::ChatView;
use crate::composer::{ButtonMode, Composer, ComposerEvent, ComposerState};
use crate::fake::{FactoryHandle, FakeFactory, Step};
use crate::hub::ChatHub;

struct Env {
    dir: tempfile::TempDir,
    factory: Arc<FakeFactory>,
    hub: Entity<ChatHub>,
    store: ChatStore,
}

fn env(cx: &mut TestAppContext, factory: Arc<FakeFactory>) -> Env {
    cx.update(crate::init);
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("proj").join("src")).unwrap();
    std::fs::write(
        dir.path().join("proj").join("src").join("main.rs"),
        "fn main() {}",
    )
    .unwrap();
    std::fs::write(dir.path().join("proj").join("README.md"), "# x").unwrap();
    let store = ChatStore::builder()
        .path(dir.path().join("chat.db"))
        .factory(Arc::new(FactoryHandle(factory.clone())))
        .open()
        .unwrap();
    let s2 = store.clone();
    let hub = cx.update(|cx| ChatHub::create(s2, Theme::dark(), cx));
    Env {
        dir,
        factory,
        hub,
        store,
    }
}

impl Env {
    fn project(&self) -> PathBuf {
        self.dir.path().join("proj")
    }
}

fn approval_script() -> Arc<FakeFactory> {
    FakeFactory::new(|_, _| {
        vec![
            Step::now(AgentEvent::Status(AgentStatus::Working)),
            Step::now(AgentEvent::Text {
                text: "Voy a ejecutar algo.".into(),
                delta: false,
            }),
            Step::now(AgentEvent::ApprovalRequest {
                id: "req-1".into(),
                tool: "Bash".into(),
                detail: "rm -rf target".into(),
            }),
            Step::now(AgentEvent::Status(AgentStatus::WaitingForInput)),
        ]
    })
}

fn plan_script() -> Arc<FakeFactory> {
    FakeFactory::new(|_, _| {
        vec![
            Step::now(AgentEvent::Status(AgentStatus::Working)),
            Step::now(AgentEvent::ToolCall {
                id: "plan-call".into(),
                kind: agents_driver::ToolKind::Other("ExitPlanMode".into()),
                title: "ExitPlanMode".into(),
                input_json: serde_json::json!({"plan": "# Plan

- revisar
- editar"}),
            }),
            Step::now(AgentEvent::ApprovalRequest {
                id: "plan-1".into(),
                tool: "ExitPlanMode".into(),
                detail: "{}".into(),
            }),
            Step::now(AgentEvent::Status(AgentStatus::WaitingForInput)),
        ]
    })
}

fn questions_script() -> Arc<FakeFactory> {
    let detail = r#"{"questions":[
        {"question":"¿Qué framework usamos?","header":"Framework",
         "options":[{"label":"React","description":"Componentes"},
                    {"label":"Vue","description":"Progresivo"},
                    {"label":"Svelte","description":"Compilado"}],
         "multiSelect":false},
        {"question":"¿Qué tests?","header":"Tests",
         "options":[{"label":"Unitarios","description":""},
                    {"label":"E2E","description":""}],
         "multiSelect":true}]}"#
        .to_string();
    FakeFactory::new(move |_, _| {
        vec![
            Step::now(AgentEvent::Status(AgentStatus::Working)),
            Step::now(AgentEvent::ApprovalRequest {
                id: "q-1".into(),
                tool: "AskUserQuestion".into(),
                detail: detail.clone(),
            }),
            Step::now(AgentEvent::Status(AgentStatus::WaitingForInput)),
        ]
    })
}

/// Runs the executors until `pred` holds (background tasks, the update pump...).
fn settle(
    vcx: &mut VisualTestContext,
    what: &str,
    mut pred: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        vcx.run_until_parked();
        if pred(vcx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for: {what}");
}

fn thread_view<'a>(
    cx: &'a mut TestAppContext,
    e: &Env,
) -> (
    Entity<ChatView>,
    &'a mut VisualTestContext,
    chat_core::ThreadRuntime,
) {
    let mut spec = ThreadSpec::new(e.project(), AgentKind::ClaudeCode);
    spec.permission = PermissionMode::Ask;
    let rec = e.store.create_thread(spec).unwrap();
    let rt = e.store.open(rec.id).unwrap();
    let hub = e.hub.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ChatView::loading(hub, Theme::dark(), cx));
    let rt2 = rt.clone();
    view.update(vcx, |v, cx| v.bind_runtime(rt2, cx));
    (view, vcx, rt)
}

// ---------------------------------------------------------------------------------------------
// Composer
// ---------------------------------------------------------------------------------------------

fn composer<'a>(
    cx: &'a mut TestAppContext,
    e: &Env,
) -> (
    Entity<Composer>,
    &'a mut VisualTestContext,
    Rc<RefCell<Vec<ComposerEvent>>>,
) {
    let hub = e.hub.clone();
    let (c, vcx) = cx.add_window_view(move |_, cx| Composer::new(hub, Theme::dark(), cx));
    let events = Rc::new(RefCell::new(Vec::new()));
    let log = events.clone();
    let sub = vcx.update(|_, cx| {
        cx.subscribe(&c, move |_, ev: &ComposerEvent, _| {
            log.borrow_mut().push(ev.clone())
        })
    });
    std::mem::forget(sub);
    c.update_in(vcx, |c, window, cx| c.focus(window, cx));
    vcx.run_until_parked();
    (c, vcx, events)
}

#[gpui::test]
fn enter_sends_and_shift_enter_adds_a_line(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, events) = composer(cx, &e);
    vcx.simulate_input("hola");
    vcx.simulate_keystrokes("shift-enter");
    vcx.simulate_input("mundo");
    assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "hola\nmundo");
    assert!(events.borrow().is_empty(), "shift+enter must not send");
    vcx.simulate_keystrokes("enter");
    assert_eq!(
        *events.borrow(),
        vec![ComposerEvent::Send {
            text: "hola\nmundo".into(),
            attachments: vec![]
        }]
    );
    assert_eq!(
        c.read_with(vcx, |c, cx| c.text(cx)),
        "",
        "the field is cleared after sending"
    );
}

#[gpui::test]
fn enter_on_an_empty_field_sends_nothing(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (_c, vcx, events) = composer(cx, &e);
    vcx.simulate_keystrokes("enter");
    vcx.simulate_input("   ");
    vcx.simulate_keystrokes("enter");
    assert!(events.borrow().is_empty());
}

#[gpui::test]
fn round_button_is_send_then_stop(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, events) = composer(cx, &e);
    assert_eq!(
        c.read_with(vcx, |c, cx| c.button_mode(cx)),
        ButtonMode::Disabled
    );
    c.update(vcx, |c, cx| c.set_text("algo", cx));
    assert_eq!(
        c.read_with(vcx, |c, cx| c.button_mode(cx)),
        ButtonMode::Send
    );
    c.update(vcx, |c, cx| c.press_round_button(cx));
    assert_eq!(events.borrow().len(), 1);
    // A turn is running: with text the button queues, without text it stops.
    c.update(vcx, |c, cx| {
        c.set_state(
            ComposerState {
                working: true,
                ..ComposerState::default()
            },
            cx,
        );
        c.set_text("otra cosa", cx);
    });
    assert_eq!(
        c.read_with(vcx, |c, cx| c.button_mode(cx)),
        ButtonMode::Queue
    );
    c.update(vcx, |c, cx| c.press_round_button(cx));
    assert!(matches!(
        events.borrow().last(),
        Some(ComposerEvent::Send { text, .. }) if text == "otra cosa"
    ));
    // With an empty field the same button interrupts.
    c.update(vcx, |c, cx| {
        c.set_text("", cx);
        c.press_round_button(cx);
    });
    assert_eq!(events.borrow().last(), Some(&ComposerEvent::Stop));
}

#[gpui::test]
fn escape_stops_a_running_turn_but_first_closes_pickers(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, events) = composer(cx, &e);
    c.update(vcx, |c, cx| {
        c.set_state(
            ComposerState {
                working: true,
                ..ComposerState::default()
            },
            cx,
        );
    });
    vcx.simulate_keystrokes("escape");
    assert_eq!(*events.borrow(), vec![ComposerEvent::Stop]);
}

#[gpui::test]
fn at_sign_opens_the_file_picker_and_enter_inserts_the_path(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, events) = composer(cx, &e);
    let root = e.project();
    c.update(vcx, |c, cx| {
        c.set_state(
            ComposerState {
                project_root: Some(root.clone()),
                ..ComposerState::default()
            },
            cx,
        );
    });
    vcx.simulate_input("mira @mai");
    settle(vcx, "file list", |vcx| {
        c.read_with(vcx, |c, _| c.is_mention_open())
    });
    // the walk finishes in the background; the picker then lists src/main.rs
    settle(vcx, "mention items", |vcx| {
        vcx.simulate_keystrokes("down");
        c.read_with(vcx, |c, cx| c.text(cx)).contains("@mai")
            && e.hub.read_with(vcx, |h, _| h.files_for(&root).is_some())
    });
    vcx.simulate_keystrokes("enter");
    assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "mira @src/main.rs ");
    assert!(
        events.borrow().is_empty(),
        "accepting a mention must not send the message"
    );
    assert!(!c.read_with(vcx, |c, _| c.is_mention_open()));
}

#[gpui::test]
fn the_mention_popover_takes_up_down_and_tab_instead_of_the_text_field(cx: &mut TestAppContext) {
    use ui_kit::testing::{press, type_text};
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, events) = composer(cx, &e);
    let root = e.project();
    c.update(vcx, |c, cx| {
        c.set_state(
            ComposerState {
                project_root: Some(root.clone()),
                ..ComposerState::default()
            },
            cx,
        );
    });
    type_text(vcx, "@");
    // The four ambient kinds come first, then the project's two files.
    settle(vcx, "the entries are listed", |vcx| {
        c.read_with(vcx, |c, _| {
            c.mention_state().is_some_and(|(items, _)| items.len() == 6)
        })
    });
    let items = c.read_with(vcx, |c, _| c.mention_state().unwrap().0.to_vec());
    assert_eq!(
        &items[..4],
        ["ctx:git", "ctx:terminal", "ctx:error", "ctx:web"]
    );
    assert_eq!(c.read_with(vcx, |c, _| c.mention_state().unwrap().1), 0);
    press(vcx, "down");
    assert_eq!(c.read_with(vcx, |c, _| c.mention_state().unwrap().1), 1);
    press(vcx, "up");
    assert_eq!(
        c.read_with(vcx, |c, _| c.mention_state().unwrap().1),
        0,
        "up goes back"
    );
    press(vcx, "up");
    assert_eq!(
        c.read_with(vcx, |c, _| c.mention_state().unwrap().1),
        items.len() - 1,
        "the highlight wraps around"
    );
    // Tab accepts the highlighted entry; it does not move focus and nothing is sent.
    press(vcx, "tab");
    assert_eq!(
        c.read_with(vcx, |c, cx| c.text(cx)),
        format!("@{} ", items[items.len() - 1])
    );
    assert!(!c.read_with(vcx, |c, _| c.is_mention_open()));
    assert!(events.borrow().is_empty());
    // With the popover closed, Up / Down are caret motion again: no navigation is captured.
    press(vcx, "up");
    assert!(!c.read_with(vcx, |c, _| c.is_mention_open()));
}

#[gpui::test]
fn escape_closes_the_mention_popover_without_stopping_anything(cx: &mut TestAppContext) {
    use ui_kit::testing::{press, type_text};
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, events) = composer(cx, &e);
    let root = e.project();
    c.update(vcx, |c, cx| {
        c.set_state(
            ComposerState {
                project_root: Some(root.clone()),
                working: true,
                ..ComposerState::default()
            },
            cx,
        );
    });
    type_text(vcx, "@");
    settle(vcx, "popover open", |vcx| {
        c.read_with(vcx, |c, _| c.is_mention_open())
    });
    press(vcx, "escape");
    assert!(!c.read_with(vcx, |c, _| c.is_mention_open()));
    assert!(
        events.borrow().is_empty(),
        "the first Esc only closes the picker"
    );
    press(vcx, "escape");
    assert_eq!(
        *events.borrow(),
        vec![ComposerEvent::Stop],
        "the second one stops the turn"
    );
}

#[gpui::test]
fn ctrl_enter_also_sends_and_attachments_are_removed_by_path(cx: &mut TestAppContext) {
    use ui_kit::testing::{press, type_text};
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, events) = composer(cx, &e);
    let (a, b) = (
        e.project().join("README.md"),
        e.project().join("src").join("main.rs"),
    );
    c.update(vcx, |c, cx| c.add_attachments([a.clone(), b.clone()], cx));
    vcx.run_until_parked();
    // Clicking the x of the first chip removes that path, not "whatever is at index 0 now".
    ui_kit::testing::click_id(vcx, &format!("attach-x-{}", b.display()));
    assert_eq!(
        c.read_with(vcx, |c, _| c.attachments().to_vec()),
        vec![a.clone()]
    );
    type_text(vcx, "mira");
    press(vcx, "ctrl-enter");
    assert_eq!(
        *events.borrow(),
        vec![ComposerEvent::SendNow {
            text: "mira".into(),
            attachments: vec![a]
        }]
    );
}

// ---------------------------------------------------------------------------------------------
// View + thread
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn approval_buttons_answer_through_the_runtime(cx: &mut TestAppContext) {
    let e = env(cx, approval_script());
    let (view, vcx, rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("haz algo".into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status
        == ThreadStatus::WaitingForInput
        && !s.pending_approvals().is_empty()));
    view.update(vcx, |v, cx| v.sync(cx));
    // the approval row is in the list
    let pending = view.read_with(vcx, |v, _| {
        v.rows
            .iter()
            .filter(|r| matches!(r.kind, crate::rows::RowKind::Approval { .. }))
            .count()
    });
    assert_eq!(pending, 1);
    view.update(vcx, |v, cx| v.approve("req-1", ApprovalDecision::Allow, cx));
    let end = Instant::now() + Duration::from_secs(10);
    while e.factory.approvals().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        e.factory.approvals(),
        vec![("req-1".to_string(), ApprovalDecision::Allow)]
    );
}

#[gpui::test]
fn deny_and_always_map_to_their_decisions(cx: &mut TestAppContext) {
    let e = env(cx, approval_script());
    let (view, vcx, rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("haz algo".into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| {
        !s.pending_approvals().is_empty()
    }));
    view.update(vcx, |v, cx| v.approve("req-1", ApprovalDecision::Deny, cx));
    let end = Instant::now() + Duration::from_secs(10);
    while e.factory.approvals().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(e.factory.approvals()[0].1, ApprovalDecision::Deny);
    // an id the thread does not know is reported, not sent
    view.update(vcx, |v, cx| v.approve("nope", ApprovalDecision::Always, cx));
    assert!(view.read_with(vcx, |v, _| v.notice().is_some()));
    assert_eq!(e.factory.approvals().len(), 1);
}

fn plan_view<'a>(
    cx: &'a mut TestAppContext,
    e: &Env,
) -> (
    Entity<ChatView>,
    &'a mut VisualTestContext,
    chat_core::ThreadRuntime,
    crate::rows::RowKey,
) {
    let (view, vcx, rt) = thread_view(cx, e);
    vcx.simulate_resize(gpui::size(gpui::px(1000.0), gpui::px(800.0)));
    view.update(vcx, |v, cx| v.send("planea".into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| {
        !s.pending_approvals().is_empty()
    }));
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        view.update(vcx, |v, cx| v.sync(cx));
        let key = view.read_with(vcx, |v, _| {
            v.rows.iter().find_map(|r| match &r.kind {
                crate::rows::RowKind::Plan {
                    approval: Some(_), ..
                } => Some(r.key.clone()),
                _ => None,
            })
        });
        if let Some(key) = key {
            for _ in 0..3 {
                vcx.update(|w, _| w.refresh());
                vcx.run_until_parked();
            }
            return (view, vcx, rt, key);
        }
        assert!(Instant::now() < end, "plan row never got its approval");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
fn a_plan_approval_shows_accept_and_build_on_the_plan_card(cx: &mut TestAppContext) {
    let e = env(cx, plan_script());
    let (view, vcx, _rt, key) = plan_view(cx, &e);
    let id = crate::row_view::row_id(&key);
    // the footer with "Aceptar y construir" is on the plan card
    assert!(ui_kit::testing::bounds_of(vcx, &format!("plan-actions-{id}")).is_some());
    // the generic permission card is not shown for the plan's approval
    assert!(view.read_with(vcx, |v, _| v.plan_owns_approval("plan-1")));
}

#[gpui::test]
fn accepting_a_plan_allows_it_and_switches_the_thread_to_accept_edits(cx: &mut TestAppContext) {
    let e = env(cx, plan_script());
    let (view, vcx, rt, key) = plan_view(cx, &e);
    assert_eq!(rt.record().permission, PermissionMode::Ask);
    view.update(vcx, |v, cx| v.accept_plan(&key, "plan-1", cx));
    let end = Instant::now() + Duration::from_secs(10);
    while (e.factory.approvals().is_empty()
        || rt.record().permission != PermissionMode::AcceptEdits)
        && Instant::now() < end
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        e.factory.approvals(),
        vec![("plan-1".to_string(), ApprovalDecision::Allow)]
    );
    assert_eq!(rt.record().permission, PermissionMode::AcceptEdits);
}

#[gpui::test]
fn refining_a_plan_denies_the_approval(cx: &mut TestAppContext) {
    let e = env(cx, plan_script());
    let (view, vcx, _rt, key) = plan_view(cx, &e);
    view.update(vcx, |v, cx| v.refine_plan(&key, "plan-1", cx));
    let end = Instant::now() + Duration::from_secs(10);
    while e.factory.approvals().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    // the fake agent has no custom message channel: it gets a plain deny
    assert_eq!(
        e.factory.approvals(),
        vec![("plan-1".to_string(), ApprovalDecision::Deny)]
    );
}

#[gpui::test]
fn question_card_walks_from_question_one_to_two(cx: &mut TestAppContext) {
    let e = env(cx, questions_script());
    let (view, vcx, rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("elige".into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| {
        !s.pending_approvals().is_empty()
    }));
    view.update(vcx, |v, cx| v.sync(cx));
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let key = view
        .read_with(vcx, |v, _| {
            v.rows.iter().find_map(|r| match &r.kind {
                crate::rows::RowKind::Approval { request_id, .. } if request_id == "q-1" => {
                    Some(r.key.clone())
                }
                _ => None,
            })
        })
        .expect("approval row");
    assert_eq!(
        view.read_with(vcx, |v, _| v.question_cursor(&key)),
        Some(0),
        "the card starts at question 1"
    );
    assert!(ui_kit::testing::bounds_of(vcx, "ask-q-q-1-0").is_some());
    ui_kit::testing::click_id(vcx, "ask-opt-q-1-0");
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, _| v.question_cursor(&key)),
        Some(1),
        "a single-choice click advances to question 2"
    );
    // The card now paints question 2 (the first question's text is gone from the frame).
    assert!(
        ui_kit::testing::bounds_of(vcx, "ask-q-q-1-1").is_some(),
        "question 2 is the one painted"
    );
    // (The test list keeps the old measured element around, so only presence is asserted.)
    // Enter on the card moves to the summary (both questions are not answered yet).
    ui_kit::testing::click_id(vcx, "ask-opt-q-1-0");
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    ui_kit::testing::press(vcx, "enter");
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, _| v.question_cursor(&key)),
        Some(2),
        "the summary step"
    );
}

#[gpui::test]
fn a_hidden_thread_reads_nothing_until_it_is_painted(cx: &mut TestAppContext) {
    let e = env(
        cx,
        FakeFactory::new(|_, _| {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: "hola".into(),
                    delta: false,
                }),
                Step::now(AgentEvent::Status(AgentStatus::Done)),
            ]
        }),
    );
    let (view, vcx, rt) = thread_view(cx, &e);
    rt.send("hola", vec![]).unwrap();
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    // Nothing painted the view: it did not build rows (zero work while hidden).
    assert_eq!(view.read_with(vcx, |v, _| v.row_count()), 0);
    view.update(vcx, |v, cx| v.sync(cx));
    assert!(
        view.read_with(vcx, |v, _| v.row_count()) >= 2,
        "user + assistant text"
    );
}

#[gpui::test]
fn stop_interrupts_the_thread(cx: &mut TestAppContext) {
    let e = env(
        cx,
        FakeFactory::new(|_, _| vec![Step::now(AgentEvent::Status(AgentStatus::Working))]),
    );
    let (view, vcx, rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("largo".into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status
        == ThreadStatus::Working));
    view.update(vcx, |v, cx| v.stop(cx));
    let end = Instant::now() + Duration::from_secs(10);
    while e.factory.interrupts() == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(e.factory.interrupts(), 1);
}

#[gpui::test]
fn a_draft_needs_a_project_then_creates_the_thread_on_send(cx: &mut TestAppContext) {
    let e = env(
        cx,
        FakeFactory::new(|_, _| vec![Step::now(AgentEvent::Status(AgentStatus::Done))]),
    );
    let hub = e.hub.clone();
    let (view, vcx) =
        cx.add_window_view(move |_, cx| ChatView::draft(hub, Theme::dark(), None, cx));
    // no project: nothing is created and the text goes back to the field
    view.update(vcx, |v, cx| v.send("hola".into(), vec![], cx));
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.is_draft() && v.thread_id().is_none()));
    assert_eq!(e.store.list_threads(&Default::default()).unwrap().len(), 0);
    let composer = view.read_with(vcx, |v, _| v.composer().clone());
    assert_eq!(composer.read_with(vcx, |c, cx| c.text(cx)), "hola");
    // with a project it becomes a thread and the message reaches the agent
    let root = e.project();
    view.update(vcx, |v, cx| {
        let _ = cx;
        if let crate::chat_view::ViewMode::Draft { spec, .. } = &mut v.mode_mut() {
            spec.project = Some(root.clone());
        }
        v.send("hola".into(), vec![], cx);
    });
    settle(vcx, "thread created", |vcx| {
        view.read_with(vcx, |v, _| v.thread_id().is_some())
    });
    let end = Instant::now() + Duration::from_secs(10);
    while e.factory.sent().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(e.factory.sent(), vec!["hola".to_string()]);
    assert_eq!(e.store.list_threads(&Default::default()).unwrap().len(), 1);
}

#[gpui::test]
fn a_tagged_draft_reports_its_thread_when_the_first_message_is_sent(cx: &mut TestAppContext) {
    let e = env(
        cx,
        FakeFactory::new(|_, _| vec![Step::now(AgentEvent::Status(AgentStatus::Done))]),
    );
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = seen.clone();
    cx.update(|cx| {
        cx.subscribe(&e.hub, move |_, ev: &crate::hub::ChatEvent, _| {
            if let crate::hub::ChatEvent::ThreadStarted { thread, origin } = ev {
                sink.borrow_mut().push((thread.0, origin.clone()));
            }
        })
        .detach();
    });
    let start = e.hub.update(cx, |h, _| h.effective_start());
    let handle = e.hub.update(cx, |h, cx| {
        h.new_tagged_thread_tab_with(Some(e.project()), start, "task-1".into(), cx)
    });
    let view = handle
        .downcast::<crate::tab::ChatTab>()
        .expect("a chat tab")
        .read_with(cx, |t, _| t.view().clone());
    view.update(cx, |v, cx| v.send("hola".into(), vec![], cx));
    let end = Instant::now() + Duration::from_secs(10);
    while seen.borrow().is_empty() && Instant::now() < end {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let seen = seen.borrow().clone();
    assert_eq!(seen.len(), 1, "one thread reported");
    assert!(seen[0].0 > 0, "the real thread id");
    assert_eq!(seen[0].1, "task-1", "the origin tag travels back");
}

#[gpui::test]
fn a_new_draft_starts_with_the_configured_permission_and_existing_threads_keep_theirs(
    cx: &mut TestAppContext,
) {
    let e = env(
        cx,
        FakeFactory::new(|_, _| vec![Step::now(AgentEvent::Status(AgentStatus::Done))]),
    );
    // a thread created before the setting changed
    let old = e
        .store
        .create_thread(ThreadSpec::new(e.project(), AgentKind::ClaudeCode))
        .unwrap();
    assert_eq!(old.permission, PermissionMode::Ask);

    e.hub.update(cx, |h, _| {
        h.set_default_permission(PermissionMode::ReadOnly)
    });
    // A tab made by the hub (the real path: created while the hub is being updated)...
    let handle = e
        .hub
        .update(cx, |h, cx| h.new_thread_tab(Some(e.project()), cx));
    let tab = handle.downcast::<crate::tab::ChatTab>().unwrap();
    let tab_view = tab.read_with(cx, |t, _| t.view().clone());
    let tab_spec = tab_view.read_with(cx, |v, _| v.draft_spec().cloned().unwrap());
    assert_eq!(tab_spec.permission, PermissionMode::ReadOnly);
    // ...and a view made directly.
    let hub = e.hub.clone();
    let (view, vcx) =
        cx.add_window_view(move |_, cx| ChatView::draft(hub, Theme::dark(), None, cx));
    let spec = view.read_with(vcx, |v, _| v.draft_spec().cloned().unwrap());
    assert_eq!(spec.permission, PermissionMode::ReadOnly);
    // the composer shows it and the thread is created with it
    let state = view.read_with(vcx, |v, cx| v.composer_state(cx));
    assert_eq!(state.permission, PermissionMode::ReadOnly);
    let mut spec = spec;
    spec.project = Some(e.project());
    assert_eq!(
        spec.to_thread_spec().unwrap().permission,
        PermissionMode::ReadOnly
    );
    // the old thread did not change
    let again = e.store.get_thread(old.id).unwrap().unwrap();
    assert_eq!(again.permission, PermissionMode::Ask);
}

#[gpui::test]
fn the_hub_list_follows_thread_status(cx: &mut TestAppContext) {
    let e = env(cx, approval_script());
    let (view, vcx, rt) = thread_view(cx, &e);
    let id = rt.id();
    settle(vcx, "initial list", |vcx| {
        e.hub.read_with(vcx, |h, _| h.thread(id).is_some())
    });
    view.update(vcx, |v, cx| v.send("x".into(), vec![], cx));
    settle(vcx, "waiting in the list", |vcx| {
        e.hub.read_with(vcx, |h, _| {
            h.thread(id).map(|t| t.status) == Some(ThreadStatus::WaitingForInput)
        })
    });
}

// ---------------------------------------------------------------------------------------------
// Delegation lineage (PLAN section 20)
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn a_session_that_launched_agents_outside_selachi_says_so_and_opens_the_map(
    cx: &mut TestAppContext,
) {
    use crate::lineage::{ExternalNote, external_note_line};

    // the wording
    let one = ExternalNote {
        agents: vec!["agy".into()],
        count: 1,
    };
    assert_eq!(
        external_note_line(&one),
        "Lanzó agy fuera de Selachi · 1 proceso"
    );
    let many = ExternalNote {
        agents: vec!["agy".into(), "codex".into(), "aider".into()],
        count: 3,
    };
    assert_eq!(
        external_note_line(&many),
        "Lanzó agy, codex y otros fuera de Selachi · 3 procesos"
    );

    let e = env(cx, FakeFactory::new(|_, _| Vec::new()));
    let (_view, vcx, rt) = thread_view(cx, &e);
    let parent = rt.record().id;
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        ui_kit::testing::bounds_of(vcx, "deleg-external").is_none(),
        "nothing detected: no row"
    );
    e.hub.update(vcx, |h, cx| {
        h.set_external_notes(
            std::collections::HashMap::from([(
                parent,
                ExternalNote {
                    agents: vec!["agy".into()],
                    count: 3,
                },
            )]),
            cx,
        )
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        ui_kit::testing::bounds_of(vcx, "deleg-external").is_some(),
        "the muted row is painted"
    );
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = seen.clone();
    let _sub = e.hub.update(vcx, |_, cx| {
        cx.subscribe(&e.hub, move |_, _, ev: &crate::hub::ChatEvent, _| {
            log.borrow_mut().push(ev.clone())
        })
    });
    ui_kit::testing::click_id(vcx, "deleg-external-map");
    assert_eq!(
        seen.borrow().as_slice(),
        [crate::hub::ChatEvent::OpenAgentMap(parent)]
    );
}

#[gpui::test]
fn a_parent_chat_lists_its_delegations_and_sums_their_cost(cx: &mut TestAppContext) {
    use crate::lineage::{DelegationRun, RunState};
    use chat_core::{ThreadId, ThreadLink};

    let e = env(cx, FakeFactory::new(|_, _| Vec::new()));
    let (view, vcx, rt) = thread_view(cx, &e);
    let parent = rt.record().id;
    let mut spec = ThreadSpec::new(e.project(), AgentKind::Codex);
    spec.title = Some("Revisa los tests de auth".into());
    spec.link = Some(ThreadLink {
        parent_thread_id: Some(parent),
        parent_tab: None,
        depth: 1,
        delegated_by: Some("mcp".into()),
    });
    let child = e.store.create_thread(spec).unwrap();
    let now = chat_core::now_ms();
    e.hub.update(vcx, |h, cx| {
        h.refresh(cx);
        h.set_delegation_runs(
            vec![DelegationRun {
                thread: child.id,
                state: RunState::Done,
                files_changed: 3,
                started_ms: now - 120_000,
                finished_ms: Some(now),
                cost_usd: 0.42,
                tokens: 12_000,
                summary: "Añadí tres pruebas.".into(),
                task: None,
            }],
            cx,
        );
    });
    settle(vcx, "the hub lists the child", |vcx| {
        e.hub
            .read_with(vcx, |h, _| h.children_of(parent).len() == 1)
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    // the row is on screen and its click expands it
    let id = format!("deleg-{}", child.id.0);
    assert!(
        ui_kit::testing::bounds_of(vcx, &id).is_some(),
        "the delegation row is painted"
    );
    assert!(!view.read_with(vcx, |v, _| v.delegation_open(child.id)));
    ui_kit::testing::click_id(vcx, &id);
    assert!(view.read_with(vcx, |v, _| v.delegation_open(child.id)));
    // "Ver en el mapa" asks the host to show the subagent map on that child
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = seen.clone();
    let _sub = e.hub.update(vcx, |_, cx| {
        cx.subscribe(&e.hub, move |_, _, ev: &crate::hub::ChatEvent, _| {
            log.borrow_mut().push(ev.clone())
        })
    });
    ui_kit::testing::click_id(vcx, &format!("deleg-map-{}", child.id.0));
    assert_eq!(
        seen.borrow().as_slice(),
        [crate::hub::ChatEvent::OpenAgentMap(child.id)]
    );
    // the header cost includes what was delegated, and says so
    let (text, tip) = view
        .read_with(vcx, |v, cx| v.cost_label(cx))
        .expect("a cost label");
    assert_eq!(text, "$0.42 · incluye delegaciones");
    assert!(tip.contains("Delegaciones $0.42"), "{tip}");
    // a thread that delegated nothing has no such label
    assert_eq!(
        e.hub
            .read_with(vcx, |h, _| h.delegation_cost(ThreadId(child.id.0))),
        0.0
    );
}

mod card_tests;
mod delegation_tests;
mod copy_tests;
mod dronte_fake;
mod dronte_m3_tests;
mod dronte_m4_tests;
mod dronte_tests;
mod eco_tests;
mod layout_tests;
mod mem_tests;
mod memory_tests;
mod model_picker_tests;
mod taste_tests;
mod threads_tests;
mod welcome_tests;

// ---------------------------------------------------------------------------------------------
// Slash commands, drops, file links and the panel
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn interactive_only_slash_commands_never_reach_the_agent(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (view, vcx, rt) = thread_view(cx, &e);
    // `/login` opens a panel in Claude Code's terminal: the chat says so instead of sending it
    view.update(vcx, |v, cx| v.send("/login".into(), vec![], cx));
    vcx.run_until_parked();
    assert!(e.factory.sent().is_empty(), "nothing was sent to the agent");
    assert!(rt.with_state(|s| {
        s.messages
            .iter()
            .any(|m| matches!(m.role, chat_core::Role::System))
    }));
    // Remote Control: a clear note, never a request
    view.update(vcx, |v, cx| v.send("/remote-control".into(), vec![], cx));
    vcx.run_until_parked();
    assert!(e.factory.sent().is_empty());
    // a command the agent runs is sent as written
    view.update(vcx, |v, cx| {
        v.send("/compact keep the plan".into(), vec![], cx)
    });
    settle(vcx, "sent", |_| !e.factory.sent().is_empty());
    assert_eq!(e.factory.sent(), vec!["/compact keep the plan".to_string()]);
}

#[gpui::test]
fn slash_mcp_and_context_open_the_info_popover_instead_of_being_sent(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (view, vcx, _rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("/mcp".into(), vec![], cx));
    vcx.run_until_parked();
    let composer = view.read_with(vcx, |v, _| v.composer().clone());
    assert!(matches!(
        composer.read_with(vcx, |c, _| c.popup().cloned()),
        Some(crate::composer::Popup::Info)
    ));
    assert!(e.factory.sent().is_empty());
}

#[gpui::test]
fn a_drop_on_the_chat_attaches_files_and_mentions_folders(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (view, vcx, _rt) = thread_view(cx, &e);
    let paths = vec![
        e.project().join("src").join("main.rs"),
        e.project().join("src"),
    ];
    view.update(vcx, |v, cx| v.drop_paths(&paths, cx));
    vcx.run_until_parked();
    let composer = view.read_with(vcx, |v, _| v.composer().clone());
    assert_eq!(composer.read_with(vcx, |c, cx| c.text(cx)), "@src/ ");
    assert_eq!(
        composer.read_with(vcx, |c, _| c.attachments().to_vec()),
        vec![e.project().join("src").join("main.rs")]
    );
}

#[gpui::test]
fn a_file_sent_from_the_tree_is_attached_in_a_new_chat_of_its_project(cx: &mut TestAppContext) {
    // The host opens a new chat in the tree's project and drops the file on it ("Enviar al agente").
    let e = env(cx, FakeFactory::silent());
    let (hub, project) = (e.hub.clone(), e.project());
    let (view, vcx) =
        cx.add_window_view(move |_, cx| ChatView::draft(hub, Theme::dark(), Some(project), cx));
    let file = e.project().join("src").join("main.rs");
    view.update(vcx, |v, cx| v.drop_paths(std::slice::from_ref(&file), cx));
    vcx.run_until_parked();
    let composer = view.read_with(vcx, |v, _| v.composer().clone());
    assert_eq!(composer.read_with(vcx, |c, cx| c.text(cx)), "");
    assert_eq!(
        composer.read_with(vcx, |c, _| c.attachments().to_vec()),
        vec![file]
    );
}

#[gpui::test]
fn clicking_a_path_in_the_conversation_asks_the_host_to_open_it(cx: &mut TestAppContext) {
    use crate::hub::{ChatEvent, PathAction};
    let e = env(cx, FakeFactory::silent());
    let (view, vcx, _rt) = thread_view(cx, &e);
    let got: Rc<RefCell<Vec<ChatEvent>>> = Rc::default();
    let log = got.clone();
    let sub = vcx.update(|_, cx| {
        cx.subscribe(&e.hub, move |_, ev: &ChatEvent, _| {
            if matches!(
                ev,
                ChatEvent::OpenPath { .. }
                    | ChatEvent::RevealPath { .. }
                    | ChatEvent::OpenInEditor { .. }
            ) {
                log.borrow_mut().push(ev.clone());
            }
        })
    });
    let abs = e.project().join("src").join("lib.rs").display().to_string();
    view.update(vcx, |v, cx| {
        v.open_path(abs.clone(), Some(12), PathAction::Open, cx);
        v.open_path(abs.clone(), None, PathAction::Reveal, cx);
        v.open_path(abs.clone(), Some(3), PathAction::OpenInEditor, cx);
    });
    let g = got.borrow().clone();
    assert_eq!(g.len(), 3);
    assert!(matches!(
        &g[0],
        ChatEvent::OpenPath { path, line } if path == &abs && *line == Some(12)
    ));
    assert!(matches!(&g[1], ChatEvent::RevealPath { path } if path == &abs));
    assert!(matches!(
        &g[2],
        ChatEvent::OpenInEditor { path, line } if path == &abs && *line == Some(3)
    ));
    drop(sub);
}

#[gpui::test]
fn the_chat_panel_hosts_a_draft_then_a_thread_and_forwards_drops(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let hub = e.hub.clone();
    let project = e.project();
    let (panel, vcx) = cx.add_window_view(move |_, cx| {
        crate::panel::ChatPanel::new(hub, Theme::dark(), Some(project), cx)
    });
    assert!(panel.read_with(vcx, |p, cx| p.thread_id(cx)).is_none());
    panel.update(vcx, |p, cx| {
        p.drop_paths(&[e.project().join("README.md")], cx)
    });
    vcx.run_until_parked();
    let composer = panel.read_with(vcx, |p, cx| p.view().read(cx).composer().clone());
    assert_eq!(
        composer.read_with(vcx, |c, _| c.attachments().to_vec()),
        vec![e.project().join("README.md")]
    );
    // an existing thread loads in the background
    let rec = e
        .store
        .create_thread(ThreadSpec::new(e.project(), AgentKind::ClaudeCode))
        .unwrap();
    panel.update(vcx, |p, cx| p.show_thread(rec.id, cx));
    settle(vcx, "thread bound", |vcx| {
        panel.read_with(vcx, |p, cx| p.thread_id(cx)) == Some(rec.id)
    });
}

#[gpui::test]
fn scheduling_from_a_thread_reaches_the_host_and_the_chip_shows_what_is_pending(
    cx: &mut TestAppContext,
) {
    let e = env(cx, FakeFactory::silent());
    let schedules = store::Schedules::transient();
    let global = schedules.clone();
    cx.update(|cx| cx.set_global(crate::ScheduleGlobal(global)));
    let (view, vcx, rt) = thread_view(cx, &e);
    let got: Rc<RefCell<Vec<(i64, String, i64)>>> = Rc::default();
    let log = got.clone();
    let _sub = vcx.update(|_, cx| {
        cx.subscribe(&e.hub, move |_, ev: &crate::hub::ChatEvent, _| {
            if let crate::hub::ChatEvent::Schedule {
                thread,
                text,
                attachments,
                at_ms,
            } = ev
            {
                assert_eq!(attachments, &[std::path::PathBuf::from("a.png")]);
                log.borrow_mut().push((thread.0, text.clone(), *at_ms));
            }
        })
    });
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, _| v.scheduled_len()),
        0,
        "no chip yet"
    );

    // The composer's "Programar envío" asks the host; the thread id is the view's own.
    let composer = view.read_with(vcx, |v, _| v.composer().clone());
    composer.update(vcx, |_, cx| {
        cx.emit(ComposerEvent::Schedule {
            text: "revisa el PR".into(),
            attachments: vec!["a.png".into()],
            at_ms: 777,
        })
    });
    vcx.run_until_parked();
    assert_eq!(
        *got.borrow(),
        vec![(rt.id().0, "revisa el PR".to_string(), 777)]
    );

    // The host (the app shell) stores it and tells the views: the chip appears.
    let now = store::now_ms();
    schedules
        .lock()
        .push(store::Schedule::new(
            1,
            store::Destination::Chat {
                thread_id: rt.id().0,
            },
            "revisa el PR",
            now + 60_000,
            now,
        ))
        .unwrap();
    e.hub.update(vcx, |h, cx| h.notify_schedules(cx));
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, _| v.scheduled_len()), 1);
    assert!(
        ui_kit::testing::bounds_of(vcx, "chat-scheduled").is_some(),
        "the chip is on screen"
    );

    // Once it is sent the chip is gone.
    schedules.lock().schedules_mut()[0].state = store::ScheduleState::Sent;
    e.hub.update(vcx, |h, cx| h.notify_schedules(cx));
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, _| v.scheduled_len()),
        0,
        "no chip once it is sent"
    );
}

// ---------------------------------------------------------------------------------------------
// Automatic compaction (a fake agent: its turns report the context they used)
// ---------------------------------------------------------------------------------------------

/// A turn that reports `used` of a `window` tokens of context and ends.
fn turn_at_context(used: u64, window: u64) -> Vec<Step> {
    vec![
        Step::now(AgentEvent::Usage {
            input: used,
            output: 0,
            cache_create: 0,
            cache_read: 0,
            cost_usd: None,
            context_window: Some(window),
        }),
        Step::now(AgentEvent::Status(AgentStatus::Done)),
    ]
}

fn set_compact_config(cx: &mut impl AppContext, e: &Env, enabled: bool, at: u8) {
    let mut cfg = std::collections::BTreeMap::new();
    cfg.insert(
        "claude".to_string(),
        store::config::AutoCompact {
            enabled,
            at_percent: at,
        },
    );
    e.hub.update(cx, |h, _| h.set_auto_compact(&cfg));
}

#[gpui::test]
fn a_turn_ending_over_the_threshold_sends_compact_once_until_a_new_turn(cx: &mut TestAppContext) {
    // 90 % of a 1000-token window at the end of every turn; the default threshold is 75 %
    let e = env(cx, FakeFactory::new(|_, _| turn_at_context(900, 1000)));
    let (_view, vcx, rt) = thread_view(cx, &e);
    rt.send("primer mensaje", vec![]).unwrap();
    settle(vcx, "the automatic compaction", |_| {
        e.factory.sent().len() == 2
    });
    assert_eq!(
        e.factory.sent(),
        vec!["primer mensaje".to_string(), "/compact".to_string()],
        "the compaction is sent at the end of the turn, once"
    );
    // The compaction turn ends too, with no new user message: nothing more is sent.
    vcx.run_until_parked();
    assert_eq!(
        e.factory.sent().len(),
        2,
        "no second compaction without a new turn"
    );
    // A new user turn enables the next one.
    rt.send("segundo mensaje", vec![]).unwrap();
    settle(vcx, "the second compaction", |_| {
        e.factory.sent().len() == 4
    });
    assert_eq!(e.factory.sent()[3], "/compact");
}

#[gpui::test]
fn switched_off_in_settings_or_for_the_thread_no_compaction_is_sent(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::new(|_, _| turn_at_context(900, 1000)));
    set_compact_config(cx, &e, false, 75);
    let (_view, vcx, rt) = thread_view(cx, &e);
    rt.send("uno", vec![]).unwrap();
    settle(vcx, "the turn", |_| !e.factory.sent().is_empty());
    vcx.run_until_parked();
    assert_eq!(
        e.factory.sent(),
        vec!["uno".to_string()],
        "off for the agent"
    );
    // the composer offers the button instead
    let chip = rt.with_state(|st| {
        let setting = chat_core::compact::CompactSetting {
            enabled: false,
            at_percent: 75,
        };
        chat_core::compact::chip(&st.compact_facts(setting, true))
    });
    assert!(
        chip.is_some_and(|c| c.can_compact),
        "the chip offers Compactar ahora"
    );

    // on again, but switched off for this thread
    set_compact_config(vcx, &e, true, 75);
    rt.set_auto_compact_off(true).unwrap();
    rt.send("dos", vec![]).unwrap();
    settle(vcx, "the second turn", |_| e.factory.sent().len() == 2);
    vcx.run_until_parked();
    assert_eq!(e.factory.sent().len(), 2, "off for this thread");

    // the button compacts by hand, and the decision waits for a new turn again
    e.hub.update(vcx, |h, _| h.compact_thread(rt.id()).unwrap());
    settle(vcx, "the manual compaction", |_| {
        e.factory.sent().len() == 3
    });
    assert_eq!(e.factory.sent()[2], "/compact");
}

// ---------------------------------------------------------------------------------------------
// "Nuevo hilo con este mensaje": the draft moves to a new thread, nothing is sent
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn the_new_task_hint_moves_the_draft_to_a_new_thread_of_the_same_agent(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (c, vcx) = cx.add_window_view(|_, cx| Composer::new(e.hub.clone(), Theme::dark(), cx));
    let state = ComposerState {
        agent: AgentKind::ClaudeCode,
        model: Some("claude-opus-5-5".into()),
        project_root: Some(e.project()),
        context: Some(chat_core::ContextUsage {
            used_tokens: 800,
            window_tokens: 1000,
            percent: 80.0,
        }),
        hygiene: crate::composer::Hygiene {
            turns: 9,
            last_user: Some(
                "Revisa el parser de los comandos del terminal y los tests de integración".into(),
            ),
            ..Default::default()
        },
        ..ComposerState::default()
    };
    c.update(vcx, |c, cx| {
        c.set_state(state, cx);
    });
    let got: Rc<RefCell<Vec<crate::hub::ChatEvent>>> = Rc::default();
    let log = got.clone();
    let _sub = vcx.update(|_, cx| {
        cx.subscribe(&e.hub, move |_, ev: &crate::hub::ChatEvent, _| {
            log.borrow_mut().push(ev.clone())
        })
    });
    let message = "Ahora arregla el color del botón de guardar en la pantalla de ajustes";
    c.update(vcx, |c, cx| c.set_text(message, cx));
    vcx.run_until_parked();
    // the hint's action (the same path as its button)
    c.update(vcx, |c, cx| c.run_advice(cx));
    vcx.run_until_parked();

    let events = got.borrow();
    let [crate::hub::ChatEvent::NewThreadFromDraft(draft)] = events.as_slice() else {
        panic!("one NewThreadFromDraft expected, got {events:?}");
    };
    assert_eq!(draft.text, message);
    assert_eq!(draft.agent, AgentKind::ClaudeCode);
    assert_eq!(draft.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(draft.project, Some(e.project()));
    // the source field is empty now: the draft moved
    assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "");
    assert!(e.factory.sent().is_empty(), "nothing was sent");
}

#[gpui::test]
fn a_new_thread_from_a_draft_takes_its_agent_and_text_and_sends_nothing(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let hub = e.hub.clone();
    let project = e.project();
    let (view, vcx) =
        cx.add_window_view(move |_, cx| ChatView::draft(hub, Theme::dark(), Some(project), cx));
    let draft = crate::hub::DraftPrefill {
        project: Some(e.project()),
        agent: AgentKind::Codex,
        model: Some("gpt-x".into()),
        text: "Ahora arregla el color del botón".into(),
        attachments: Vec::new(),
    };
    vcx.update(|window, cx| view.update(cx, |v, cx| v.prefill_draft(draft, window, cx)));
    vcx.run_until_parked();
    assert!(e.factory.sent().is_empty(), "the draft is not sent");
    let (agent, model) = view.read_with(vcx, |v, _| {
        let s = v.draft_spec().expect("a draft");
        (s.agent.clone(), s.model.clone())
    });
    assert_eq!(agent, AgentKind::Codex);
    assert_eq!(model.as_deref(), Some("gpt-x"));
    let text = view.read_with(vcx, |v, cx| v.composer().read(cx).text(cx));
    assert_eq!(text, "Ahora arregla el color del botón");
}

#[gpui::test]
fn a_new_chat_uses_the_pinned_default_or_the_last_configuration(cx: &mut TestAppContext) {
    use agents_driver::PermissionMode;
    use store::config::ChatStartConfig;

    let e = env(cx, FakeFactory::silent());
    let start = |agent: &str, model: &str, permission: &str| ChatStartConfig {
        agent: agent.into(),
        model: model.into(),
        effort: "high".into(),
        permission: permission.into(),
    };
    let mut cfg = store::ChatConfig {
        last: Some(start("opencode", "big-pickle", "read_only")),
        ..store::ChatConfig::default()
    };
    e.hub.update(cx, |h, cx| h.set_chat_config(&cfg, cx));
    let spec_of = |hub: &Entity<ChatHub>, cx: &mut TestAppContext| {
        cx.update(|app| {
            let tab = hub.update(app, |h, cx| h.new_thread_tab(None, cx));
            let view = tab
                .downcast::<crate::tab::ChatTab>()
                .expect("a chat tab")
                .read(app)
                .view()
                .clone();
            view.read(app).draft_spec().cloned().expect("a draft")
        })
    };

    // Nothing pinned: the last configuration is remembered.
    let spec = spec_of(&e.hub, cx);
    assert_eq!(spec.agent, AgentKind::OpenCode);
    assert_eq!(spec.model.as_deref(), Some("big-pickle"));
    assert_eq!(spec.effort.as_deref(), Some("high"));
    assert_eq!(spec.permission, PermissionMode::ReadOnly);

    // A pinned default wins over the last one.
    cfg.default = Some(start("codex", "gpt-5-codex", "accept_edits"));
    e.hub.update(cx, |h, cx| h.set_chat_config(&cfg, cx));
    let spec = spec_of(&e.hub, cx);
    assert_eq!(spec.agent, AgentKind::Codex);
    assert_eq!(spec.model.as_deref(), Some("gpt-5-codex"));
    assert_eq!(spec.permission, PermissionMode::AcceptEdits);

    // With remember_last off and no default, an unpinned chat starts on the agent default.
    let bare = store::ChatConfig {
        remember_last: false,
        ..store::ChatConfig::default()
    };
    e.hub.update(cx, |h, cx| {
        h.set_chat_config(&bare, cx);
        h.set_default_permission(PermissionMode::Ask);
    });
    let spec = spec_of(&e.hub, cx);
    assert_eq!(spec.agent, AgentKind::ClaudeCode);
    assert_eq!(spec.model, None);
    assert_eq!(spec.permission, PermissionMode::Ask);
}

// ---------------------------------------------------------------------------------------------
// Wave EX2-I: queue, pin/archive, viewer, export
// ---------------------------------------------------------------------------------------------

use crate::hub::ExportFormat;

fn working_factory() -> Arc<FakeFactory> {
    FakeFactory::new(|_, _| vec![Step::now(AgentEvent::Status(AgentStatus::Working))])
}

#[gpui::test]
fn messages_sent_while_busy_wait_in_the_queue_and_can_be_edited_or_removed(
    cx: &mut TestAppContext,
) {
    let e = env(cx, working_factory());
    let (view, vcx, rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("primero".into(), vec![], cx));
    settle(vcx, "working", |_| {
        rt.with_state(|s| s.status == ThreadStatus::Working)
    });
    view.update(vcx, |v, cx| v.send("segundo".into(), vec![], cx));
    settle(vcx, "queued", |_| rt.queued().len() == 1);
    let q = rt.queued();
    assert_eq!(q[0].text, "segundo");

    // The queue card is built (it only exists while there is a queue).
    assert!(view.update(vcx, |v, cx| v.queue_card(cx).is_some()));

    // Editar: it goes back to the composer and leaves the queue.
    let id = q[0].id;
    view.update(vcx, |v, cx| v.queue_edit(id, "editado".into(), cx));
    assert!(rt.queued().is_empty());
    assert_eq!(
        view.read_with(vcx, |v, cx| v.composer().read(cx).text(cx)),
        "editado"
    );

    // Quitar: dropped from the queue.
    view.update(vcx, |v, cx| v.send("tercero".into(), vec![], cx));
    settle(vcx, "queued again", |_| rt.queued().len() == 1);
    let id = rt.queued()[0].id;
    view.update(vcx, |v, cx| v.queue_remove(id, cx));
    assert!(rt.queued().is_empty());
}

#[gpui::test]
fn the_queue_row_text_stays_painted_while_hovered(cx: &mut TestAppContext) {
    let e = env(cx, working_factory());
    let (view, vcx, rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("primero".into(), vec![], cx));
    settle(vcx, "working", |_| {
        rt.with_state(|s| s.status == ThreadStatus::Working)
    });
    view.update(vcx, |v, cx| v.send(LONG_QUEUE_TEXT.into(), vec![], cx));
    settle(vcx, "queued", |_| rt.queued().len() == 1);
    let id = rt.queued()[0].id;
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let sel = format!("queue-text-{id}");
    let before = ui_kit::testing::bounds_of(vcx, &sel).expect("queue row text painted");
    assert!(
        before.size.width > gpui::px(0.0),
        "empty queue text: {before:?}"
    );

    // Hover the row: only the background and the actions change; the text keeps painting.
    vcx.simulate_mouse_move(before.center(), None, gpui::Modifiers::none());
    vcx.run_until_parked();
    let after = ui_kit::testing::bounds_of(vcx, &sel).expect("queue row text vanished on hover");
    assert!(
        after.size.width > gpui::px(0.0) && after.size.height > gpui::px(0.0),
        "queue row text collapsed on hover: {after:?}"
    );

    // The header label is a whole word, never clipped to "En" by the badge that follows it.
    let label = ui_kit::testing::bounds_of(vcx, "queue-label").expect("queue header label");
    assert!(
        label.size.width > gpui::px(30.0),
        "queue header label clipped: {label:?}"
    );
}

const LONG_QUEUE_TEXT: &str = "Al acomodar el panel utiliza el resizable del motion kit y tambien al intentar acomodar se pone en negro el chat hasta que se acomoda";

#[gpui::test]
fn send_now_interrupts_the_running_turn(cx: &mut TestAppContext) {
    let e = env(cx, working_factory());
    *e.factory.on_interrupt.lock().unwrap() = vec![AgentEvent::Status(AgentStatus::Done)];
    let (view, vcx, rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("primero".into(), vec![], cx));
    settle(vcx, "working", |_| {
        rt.with_state(|s| s.status == ThreadStatus::Working)
    });
    view.update(vcx, |v, cx| v.send("segundo".into(), vec![], cx));
    settle(vcx, "queued", |_| rt.queued().len() == 1);
    let id = rt.queued()[0].id;
    view.update(vcx, |v, cx| v.queue_send_now(id, cx));
    settle(vcx, "interrupted", |_| e.factory.interrupts() >= 1);
}

#[gpui::test]
fn pinned_threads_get_their_own_group(cx: &mut TestAppContext) {
    use crate::thread_list::{GroupMode, ListItem, build_items};
    let e = env(cx, FakeFactory::silent());
    let proj = e.project();
    let mut spec = ThreadSpec::new(&proj, AgentKind::ClaudeCode);
    spec.title = Some("fijado".into());
    let pinned = e.store.create_thread(spec).unwrap();
    e.store.pin_thread(pinned.id, true).unwrap();
    let mut spec = ThreadSpec::new(&proj, AgentKind::ClaudeCode);
    spec.title = Some("normal".into());
    e.store.create_thread(spec).unwrap();
    let threads = e
        .store
        .list_threads(&chat_core::ThreadFilter::default())
        .unwrap();
    let items = build_items(
        &threads,
        GroupMode::Status,
        &std::collections::HashSet::new(),
    );
    let labels: Vec<String> = items
        .iter()
        .filter_map(|i| match i {
            ListItem::Header { label, .. } => Some(label.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(labels.first().map(String::as_str), Some("Fijadas"));
}

#[gpui::test]
fn the_image_viewer_opens_decodes_and_releases_its_bitmap(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (view, vcx, _rt) = thread_view(cx, &e);
    let path = e.dir.path().join("shot.png");
    image::RgbaImage::from_fn(2400, 1600, |x, y| image::Rgba([x as u8, y as u8, 3, 255]))
        .save(&path)
        .unwrap();
    view.update(vcx, |v, cx| v.debug_attach(vec![path.clone()], cx));
    view.update_in(vcx, |v, window, cx| v.debug_open_viewer(0, window, cx));
    settle(vcx, "the viewer decodes", |vcx| {
        vcx.update(|w, _| w.refresh());
        view.read_with(vcx, |v, _| v.viewer_has_image())
    });
    assert!(view.read_with(vcx, |v, _| v.viewer_is_open()));
    view.update_in(vcx, |v, window, cx| v.close_viewer(window, cx));
    assert!(!view.read_with(vcx, |v, _| v.viewer_is_open()));
    assert!(!view.read_with(vcx, |v, _| v.viewer_has_image()));
}

#[gpui::test]
fn export_copies_the_markdown_to_the_clipboard(cx: &mut TestAppContext) {
    let e = env(
        cx,
        FakeFactory::new(|_, _| {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: "respuesta de prueba".into(),
                    delta: false,
                }),
                Step::now(AgentEvent::Status(AgentStatus::Done)),
            ]
        }),
    );
    let (view, vcx, rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("pregunta".into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    vcx.run_until_parked();
    view.update(vcx, |v, cx| v.export_copy(ExportFormat::Markdown, cx));
    let copied = vcx
        .read_from_clipboard()
        .and_then(|i| i.text())
        .unwrap_or_default();
    assert!(copied.contains("pregunta"), "{copied}");
    assert!(copied.contains("respuesta de prueba"), "{copied}");
    assert!(view.read_with(vcx, |v, _| v.toast.is_some()));
}

// ---------------------------------------------------------------------------------------------
// Selecting text: the row keeps its layout and the hover bar does not follow the pointer
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn selecting_text_keeps_the_row_layout_and_freezes_the_hover_bar(cx: &mut TestAppContext) {
    use crate::rows::RowKind;
    use ui_kit::SelPos;

    let e = env(
        cx,
        FakeFactory::new(|_, _| {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: "Una respuesta con texto suficiente para arrastrar y seleccionar.\n\n\
                           Segunda línea de la respuesta."
                        .into(),
                    delta: false,
                }),
                Step::now(AgentEvent::Status(AgentStatus::Done)),
            ]
        }),
    );
    let (view, vcx, rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("hola".into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    settle(vcx, "the rows", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        view.read_with(vcx, |v, _| {
            v.rows
                .iter()
                .any(|r| matches!(r.kind, RowKind::Text { .. }))
        })
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let key = view
        .read_with(vcx, |v, _| {
            v.rows
                .iter()
                .find(|r| matches!(r.kind, RowKind::Text { .. }))
                .map(|r| r.key.clone())
        })
        .expect("the reply is painted");
    let id = crate::row_view::row_id(&key);
    let row_sel = format!("row-hover-{id}");
    let row_before = ui_kit::testing::bounds_of(vcx, &row_sel).expect("row painted");
    let group = view
        .read_with(vcx, |v, _| v.selections.get(&(key.clone(), 0)).cloned())
        .expect("the message selection group");
    let first = group.position_of(SelPos::new(0, 0)).expect("painted");
    let last_seg = *group.painted_segments().last().expect("segments painted");
    let last = group
        .position_of(SelPos::new(last_seg, 3))
        .expect("painted");
    let start = gpui::point(first.x, first.y + gpui::px(6.0));
    let end = gpui::point(last.x, last.y + gpui::px(6.0));
    let text_before = group.bounds_of(last_seg).expect("text painted");

    // Hovering the text shows the bar, absolutely: the row and its text keep their bounds.
    vcx.simulate_mouse_move(start, None::<gpui::MouseButton>, gpui::Modifiers::none());
    vcx.run_until_parked();
    assert!(
        view.read_with(vcx, |v, _| v.bar_built.as_ref() == Some(&key)),
        "the hover bar shows over the row"
    );
    assert_eq!(ui_kit::testing::bounds_of(vcx, &row_sel), Some(row_before));

    // Press and drag: a selection appears (with its own floating bar) but the row must not grow
    // and the text must not move under the cursor.
    vcx.simulate_event(gpui::MouseDownEvent {
        position: start,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    assert!(
        view.read_with(vcx, |v, _| v.selecting),
        "a selection drag is in progress"
    );
    vcx.run_until_parked();
    vcx.simulate_mouse_move(end, gpui::MouseButton::Left, gpui::Modifiers::none());
    vcx.run_until_parked();
    assert!(
        group.selected_text().is_some_and(|t| !t.trim().is_empty()),
        "the drag selected text"
    );
    assert_eq!(
        ui_kit::testing::bounds_of(vcx, &row_sel),
        Some(row_before),
        "the row must not grow while selecting (the selection bar is an overlay)"
    );
    assert_eq!(
        group.bounds_of(last_seg),
        Some(text_before),
        "the text must not move under the cursor"
    );
    assert!(
        ui_kit::testing::bounds_of(vcx, &format!("sel-bar-{id}")).is_some(),
        "the selection bar is still offered"
    );

    // While dragging, moving away does not move the hover state: the bar stays as it was.
    let away = gpui::point(gpui::px(2.0), gpui::px(2.0));
    vcx.simulate_mouse_move(away, gpui::MouseButton::Left, gpui::Modifiers::none());
    vcx.run_until_parked();
    assert!(
        view.read_with(vcx, |v, _| v.bar_built.as_ref() == Some(&key)),
        "the hover bar is frozen during the drag"
    );

    // Releasing ends the drag and the layout stays put.
    vcx.simulate_event(gpui::MouseUpEvent {
        position: away,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
    });
    vcx.run_until_parked();
    assert!(
        !view.read_with(vcx, |v, _| v.selecting),
        "releasing ends the selection drag"
    );
    assert_eq!(ui_kit::testing::bounds_of(vcx, &row_sel), Some(row_before));
}

#[gpui::test]
fn slash_plans_opens_the_panel_with_the_plan_of_the_chat(cx: &mut TestAppContext) {
    let e = env(cx, plan_script());
    let (view, vcx, _rt, _key) = plan_view(cx, &e);
    // `/planes` is the same command.
    view.update(vcx, |v, cx| v.send("/planes".into(), vec![], cx));
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let shown = view.read_with(vcx, |v, cx| {
            v.plans
                .panel
                .as_ref()
                .map(|p| p.read(cx).shown().to_vec())
                .unwrap_or_default()
        });
        if let Some(p) = shown.first() {
            assert_eq!((p.title.as_str(), p.version), ("Plan", 1));
            assert_eq!(p.status, chat_core::PlanStatus::Pending);
            break;
        }
        assert!(
            Instant::now() < end,
            "the plans panel never listed the plan"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(ui_kit::testing::bounds_of(vcx, "plans-panel").is_some());
    let plan = view.read_with(vcx, |v, cx| {
        v.plans.panel.as_ref().unwrap().read(cx).shown()[0].clone()
    });
    // Showing the plan consumes the scroll target (its row exists; a list that fits the
    // viewport has nothing to scroll, so only the target is observable here).
    view.update(vcx, |v, cx| v.show_plan(plan.version, cx));
    assert_eq!(view.read_with(vcx, |v, _| v.plans.reveal), None);
    // A plan of a thread that is not open waits in the hub for its tab, then is consumed once.
    let other = chat_core::ThreadId(9_999);
    e.hub
        .update(vcx, |h, cx| h.open_thread_at_plan(other, 2, cx));
    assert_eq!(
        e.hub.update(vcx, |h, _| h.take_pending_plan(other)),
        Some(2)
    );
    assert_eq!(e.hub.update(vcx, |h, _| h.take_pending_plan(other)), None);
}

#[gpui::test]
fn the_plan_card_asks_for_a_task_without_folding(cx: &mut TestAppContext) {
    let e = env(cx, plan_script());
    let (view, vcx, rt, key) = plan_view(cx, &e);
    let id = crate::row_view::row_id(&key);
    let asked = Rc::new(RefCell::new(Vec::new()));
    let seen = asked.clone();
    let hub = e.hub.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&hub, move |_, ev: &crate::hub::ChatEvent, _| {
            if let crate::hub::ChatEvent::CreateTask { thread, text } = ev {
                seen.borrow_mut().push((*thread, text.clone()));
            }
        })
        .detach();
    });
    ui_kit::testing::click_id(vcx, &format!("plan-task-{id}"));
    vcx.run_until_parked();
    let asked = asked.borrow();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].0, rt.id());
    assert!(!asked[0].1.trim().is_empty());
    assert!(ui_kit::testing::bounds_of(vcx, &format!("plan-actions-{id}")).is_some());
    let _ = view;
}
