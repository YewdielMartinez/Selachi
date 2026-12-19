//! Taste: the consent card of a new thread, the hidden delivery with the first message, `/taste`
//! and "Guardar como preferencia". The home is a temp folder: nothing reads the real one.

use super::*;
use chat_core::taste::{Decision, TasteStore};
use ui_kit::testing::{bounds_of, click_id};

const TASTE: &str =
    "- Siempre usa tabs\n- Responde corto\n- Nunca uses unwrap\n- Commits pequeños\n";

fn done() -> Arc<FakeFactory> {
    FakeFactory::new(|_, _| vec![Step::now(AgentEvent::Status(AgentStatus::Done))])
}

/// A taste folder with `TASTE`, wired into the hub.
fn with_taste(cx: &mut TestAppContext, e: &Env, text: &str) -> (tempfile::TempDir, TasteStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = TasteStore::new(dir.path().join(".selachi"));
    store.save_text(text).unwrap();
    let s2 = store.clone();
    e.hub.update(cx, |h, _| h.set_taste_store(Some(s2)));
    (dir, store)
}

fn draft<'a>(cx: &'a mut TestAppContext, e: &Env) -> (Entity<ChatView>, &'a mut VisualTestContext) {
    let (hub, project) = (e.hub.clone(), e.project());
    let (view, vcx) =
        cx.add_window_view(move |_, cx| ChatView::draft(hub, Theme::dark(), Some(project), cx));
    vcx.simulate_resize(gpui::size(gpui::px(1000.0), gpui::px(800.0)));
    vcx.run_until_parked();
    (view, vcx)
}

fn asking(view: &Entity<ChatView>, vcx: &mut VisualTestContext) -> bool {
    view.update(vcx, |v, cx| v.taste_asking(cx))
}

/// Sends `text` from the draft and waits until the agent got it.
fn send_first(view: &Entity<ChatView>, vcx: &mut VisualTestContext, e: &Env, text: &str) {
    view.update(vcx, |v, cx| v.send(text.into(), vec![], cx));
    settle(vcx, "the thread and the delivery", |vcx| {
        view.read_with(vcx, |v, _| v.thread_id().is_some()) && !e.factory.sent().is_empty()
    });
}

#[gpui::test]
fn a_new_thread_asks_and_always_sends_the_taste_with_the_first_message(cx: &mut TestAppContext) {
    let e = env(cx, done());
    let (_dir, store) = with_taste(cx, &e, TASTE);
    let (view, vcx) = draft(cx, &e);
    assert!(asking(&view, vcx));
    assert!(
        bounds_of(vcx, "taste-card").is_some(),
        "the card is on screen"
    );
    assert!(
        bounds_of(vcx, "taste-more").is_some(),
        "4 bullets: Ver todo"
    );

    click_id(vcx, "taste-always");
    assert_eq!(store.decision(&e.project()), Some(Decision::Always));
    assert!(!asking(&view, vcx), "answered: no card");

    send_first(&view, vcx, &e, "hola");
    let sent = e.factory.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with("<user_preferences>\n"), "{}", sent[0]);
    assert!(
        sent[0].contains("- Siempre usa tabs\n- Responde corto"),
        "{}",
        sent[0]
    );
    assert!(
        sent[0].ends_with("</user_preferences>\n\nhola"),
        "{}",
        sent[0]
    );
    // the bubble keeps only what the user typed, and the chip says the taste went
    let rt = view.read_with(vcx, |v, _| v.runtime().cloned().unwrap());
    rt.with_state(|st| assert_eq!(st.messages[0].plain_text(), "hola"));
    assert!(view.read_with(vcx, |v, _| v.taste.sent));
    let id = crate::row_view::row_id(&crate::rows::RowKey::User(0));
    settle(vcx, "the Taste enviado chip", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        vcx.update(|w, _| w.refresh());
        bounds_of(vcx, &format!("taste-sent-{id}")).is_some()
    });

    // the second message is plain
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    view.update(vcx, |v, cx| v.send("otra".into(), vec![], cx));
    settle(vcx, "second delivery", |_| e.factory.sent().len() == 2);
    assert_eq!(e.factory.sent()[1], "otra");

    // the next thread of the project does not ask and sends the taste again
    let (view2, vcx2) = draft(cx, &e);
    assert!(!asking(&view2, vcx2));
    view2.update(vcx2, |v, cx| v.send("segundo hilo".into(), vec![], cx));
    settle(vcx2, "second thread", |_| e.factory.sent().len() == 3);
    assert!(e.factory.sent()[2].starts_with("<user_preferences>"));
}

#[gpui::test]
fn not_in_this_project_sends_nothing_and_stays_off(cx: &mut TestAppContext) {
    let e = env(cx, done());
    let (_dir, store) = with_taste(cx, &e, TASTE);
    let (view, vcx) = draft(cx, &e);
    click_id(vcx, "taste-never");
    assert_eq!(store.decision(&e.project()), Some(Decision::Never));
    assert!(!asking(&view, vcx));
    send_first(&view, vcx, &e, "hola");
    assert_eq!(e.factory.sent(), vec!["hola".to_string()]);
    assert!(!view.read_with(vcx, |v, _| v.taste.sent));
    // asked no more for this project
    let (view2, vcx2) = draft(cx, &e);
    assert!(!asking(&view2, vcx2));
}

#[gpui::test]
fn only_this_time_sends_once_and_asks_again_next_thread(cx: &mut TestAppContext) {
    let e = env(cx, done());
    let (_dir, store) = with_taste(cx, &e, TASTE);
    let (view, vcx) = draft(cx, &e);
    click_id(vcx, "taste-once");
    assert_eq!(store.decision(&e.project()), None, "nothing stored");
    assert!(!asking(&view, vcx));
    send_first(&view, vcx, &e, "hola");
    assert!(e.factory.sent()[0].starts_with("<user_preferences>"));
    let (view2, vcx2) = draft(cx, &e);
    assert!(asking(&view2, vcx2), "a new thread asks again");
}

#[gpui::test]
fn sending_without_answering_sends_no_taste(cx: &mut TestAppContext) {
    let e = env(cx, done());
    let (_dir, store) = with_taste(cx, &e, TASTE);
    let (view, vcx) = draft(cx, &e);
    assert!(asking(&view, vcx));
    send_first(&view, vcx, &e, "hola");
    assert_eq!(e.factory.sent(), vec!["hola".to_string()]);
    assert_eq!(store.decision(&e.project()), None);
    let (view2, vcx2) = draft(cx, &e);
    assert!(asking(&view2, vcx2), "unanswered: asked again");
}

#[gpui::test]
fn the_card_needs_taste_the_switch_on_and_no_decision(cx: &mut TestAppContext) {
    let e = env(cx, done());
    // no store at all
    let (view, vcx) = draft(cx, &e);
    assert!(!asking(&view, vcx));
    // an empty taste
    let (_dir, store) = with_taste(cx, &e, "# vacío\n");
    let (view, vcx) = draft(cx, &e);
    assert!(!asking(&view, vcx));
    // switched off in Ajustes
    store.save_text(TASTE).unwrap();
    store.set_enabled(false).unwrap();
    let (view, vcx) = draft(cx, &e);
    assert!(!asking(&view, vcx));
    store.set_enabled(true).unwrap();
    let (view, vcx) = draft(cx, &e);
    assert!(asking(&view, vcx));
}

#[gpui::test]
fn ver_todo_lists_every_bullet(cx: &mut TestAppContext) {
    let e = env(cx, done());
    let (_dir, _store) = with_taste(cx, &e, TASTE);
    let (view, vcx) = draft(cx, &e);
    assert!(asking(&view, vcx));
    assert!(!view.read_with(vcx, |v, _| v.taste.expanded_for_test()));
    click_id(vcx, "taste-more");
    assert!(view.read_with(vcx, |v, _| v.taste.expanded_for_test()));
}

#[gpui::test]
fn slash_taste_appends_a_preference_and_never_reaches_the_agent(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (_dir, store) = with_taste(cx, &e, "");
    let (view, vcx, _rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| {
        v.send("/taste Prefiero tabs a espacios".into(), vec![], cx)
    });
    vcx.run_until_parked();
    assert_eq!(store.bullets(), vec!["Prefiero tabs a espacios"]);
    view.update(vcx, |v, cx| {
        v.send("/taste prefiero TABS a espacios".into(), vec![], cx)
    });
    vcx.run_until_parked();
    assert_eq!(store.bullets().len(), 1, "no duplicates");
    assert!(e.factory.sent().is_empty());
}

#[gpui::test]
fn slash_taste_alone_asks_the_host_for_the_settings_section(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (_dir, _store) = with_taste(cx, &e, "");
    let seen = Rc::new(RefCell::new(0usize));
    let sink = seen.clone();
    cx.update(|cx| {
        cx.subscribe(&e.hub, move |_, ev: &crate::hub::ChatEvent, _| {
            if matches!(ev, crate::hub::ChatEvent::OpenTasteSettings) {
                *sink.borrow_mut() += 1;
            }
        })
        .detach();
    });
    let (view, vcx, _rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("/taste".into(), vec![], cx));
    vcx.run_until_parked();
    assert_eq!(*seen.borrow(), 1);
    assert!(e.factory.sent().is_empty());
}

#[gpui::test]
fn a_message_that_states_a_preference_offers_to_save_it(cx: &mut TestAppContext) {
    let e = env(cx, done());
    let (_dir, store) = with_taste(cx, &e, "");
    let (view, vcx, rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| {
        v.send(
            "Arregla el login. Siempre usa tabs en Go. Gracias".into(),
            vec![],
            cx,
        )
    });
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    let id = crate::row_view::row_id(&crate::rows::RowKey::User(0));
    settle(vcx, "the save action", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        vcx.update(|w, _| w.refresh());
        bounds_of(vcx, &format!("taste-save-{id}")).is_some()
    });
    click_id(vcx, &format!("taste-save-{id}"));
    assert_eq!(store.bullets(), vec!["Siempre usa tabs en Go."]);
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(
        bounds_of(vcx, &format!("taste-saved-{id}")).is_some(),
        "Guardado"
    );
}

#[gpui::test]
fn history_rows_never_offer_to_save(cx: &mut TestAppContext) {
    let e = env(cx, done());
    let (_dir, _store) = with_taste(cx, &e, "");
    let mut spec = ThreadSpec::new(e.project(), AgentKind::ClaudeCode);
    spec.permission = PermissionMode::Ask;
    let rec = e.store.create_thread(spec).unwrap();
    let rt = e.store.open(rec.id).unwrap();
    rt.send("Nunca uses unwrap", vec![]).unwrap();
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    // the thread is opened afterwards: that message is history
    let hub = e.hub.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ChatView::loading(hub, Theme::dark(), cx));
    view.update(vcx, |v, cx| v.bind_runtime(rt.clone(), cx));
    let id = crate::row_view::row_id(&crate::rows::RowKey::User(0));
    for _ in 0..5 {
        view.update(vcx, |v, cx| v.sync(cx));
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
    }
    assert!(
        view.read_with(vcx, |v, _| !v.rows.is_empty()),
        "the history is shown"
    );
    assert!(bounds_of(vcx, &format!("taste-save-{id}")).is_none());
}
