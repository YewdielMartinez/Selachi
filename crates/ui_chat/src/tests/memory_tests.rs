//! Project memory in the chat: sent once when the session starts, off per chat. The notes live in
//! temp folders.

use super::*;
use crate::memory::{DEFAULT_CAP_BYTES, MemorySource};
use ui_kit::testing::{bounds_of, click_id};

fn done() -> Arc<FakeFactory> {
    FakeFactory::new(|_, _| vec![Step::now(AgentEvent::Status(AgentStatus::Done))])
}

fn with_memory(cx: &mut TestAppContext, e: &Env) -> tempfile::TempDir {
    let global = tempfile::tempdir().unwrap();
    let notes = e.project().join(".selachi").join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(
        notes.join("reglas.md"),
        "---\ntype: memory\n---\nUsa pnpm\n",
    )
    .unwrap();
    let source = MemorySource {
        global_dir: global.path().to_path_buf(),
        cap_bytes: DEFAULT_CAP_BYTES,
        project_name: Arc::new(|_| None),
    };
    e.hub
        .update(cx, |h, cx| h.set_memory_source(Some(source), cx));
    global
}

fn draft<'a>(cx: &'a mut TestAppContext, e: &Env) -> (Entity<ChatView>, &'a mut VisualTestContext) {
    let (hub, project) = (e.hub.clone(), e.project());
    let (view, vcx) =
        cx.add_window_view(move |_, cx| ChatView::draft(hub, Theme::dark(), Some(project), cx));
    vcx.simulate_resize(gpui::size(gpui::px(1000.0), gpui::px(800.0)));
    vcx.run_until_parked();
    (view, vcx)
}

fn send(view: &Entity<ChatView>, vcx: &mut VisualTestContext, e: &Env, text: &str, n: usize) {
    view.update(vcx, |v, cx| v.send(text.into(), vec![], cx));
    settle(vcx, "the delivery", |vcx| {
        view.read_with(vcx, |v, _| v.thread_id().is_some()) && e.factory.sent().len() == n
    });
    let rt = view.read_with(vcx, |v, _| v.runtime().cloned().unwrap());
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
}

#[gpui::test]
fn the_memory_goes_with_the_first_message_only(cx: &mut TestAppContext) {
    let e = env(cx, done());
    let _global = with_memory(cx, &e);
    let (view, vcx) = draft(cx, &e);
    settle(vcx, "the chip", |vcx| {
        vcx.update(|w, _| w.refresh());
        bounds_of(vcx, "memory-chip").is_some()
    });
    send(&view, vcx, &e, "hola", 1);
    send(&view, vcx, &e, "otra", 2);
    let sent = e.factory.sent();
    assert!(sent[0].starts_with("<project_memory>\n"), "{}", sent[0]);
    assert!(
        sent[0].ends_with("## reglas\nUsa pnpm\n</project_memory>\n\nhola"),
        "{}",
        sent[0]
    );
    assert_eq!(sent[1], "otra");
    let rt = view.read_with(vcx, |v, _| v.runtime().cloned().unwrap());
    rt.with_state(|st| assert_eq!(st.messages[0].plain_text(), "hola"));
}

#[gpui::test]
fn turned_off_in_a_chat_nothing_is_added(cx: &mut TestAppContext) {
    let e = env(cx, done());
    let _global = with_memory(cx, &e);
    let (view, vcx) = draft(cx, &e);
    settle(vcx, "the chip", |vcx| {
        vcx.update(|w, _| w.refresh());
        bounds_of(vcx, "memory-chip").is_some()
    });
    click_id(vcx, "memory-chip");
    click_id(vcx, "memory-toggle");
    send(&view, vcx, &e, "hola", 1);
    assert_eq!(e.factory.sent(), vec!["hola".to_string()]);
    let rt = view.read_with(vcx, |v, _| v.runtime().cloned().unwrap());
    assert!(rt.memory_off());
}

#[gpui::test]
fn a_note_written_outside_selachi_updates_the_chip(cx: &mut TestAppContext) {
    let e = env(cx, done());
    let _global = with_memory(cx, &e);
    let (view, vcx) = draft(cx, &e);
    let count = |vcx: &mut VisualTestContext| {
        vcx.update(|w, _| w.refresh());
        view.read_with(vcx, |v, _| v.memory.memory.included())
    };
    settle(vcx, "the first note", |vcx| count(vcx) == 1);
    let notes = e.project().join(".selachi").join("notes");
    std::fs::write(notes.join("otra.md"), "---\ntype: memory\n---\nx\n").unwrap();
    settle(vcx, "the second note", |vcx| count(vcx) == 2);
}
