//! The thread list: right click and the `⋯` button open the same menu, and rows that leave glide
//! and fade (reflow) without asking for frames at rest.

use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use gpui::{Modifiers, MouseButton, px, size};
use panel_api::WidthClass;
use ui_kit::testing::{bounds_of, click_id};

use crate::hub::ChatEvent;
use crate::thread_list::{ItemKey, ThreadListView};

fn listed(
    cx: &mut TestAppContext,
    n: usize,
) -> (
    Env,
    Entity<ThreadListView>,
    &mut VisualTestContext,
    Vec<chat_core::ThreadId>,
) {
    let e = env(
        cx,
        FakeFactory::new(|_, _| vec![Step::now(AgentEvent::Status(AgentStatus::Done))]),
    );
    let ids: Vec<_> = (0..n)
        .map(|_| {
            let spec = ThreadSpec::new(e.project(), AgentKind::ClaudeCode);
            e.store.create_thread(spec).unwrap().id
        })
        .collect();
    let hub = e.hub.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| {
        ThreadListView::new(hub, Theme::dark(), WidthClass::Regular, cx)
    });
    vcx.simulate_resize(size(px(320.0), px(600.0)));
    settle(vcx, "threads listed", |vcx| {
        ui_kit::motion::testing::render_frame(vcx);
        view.read_with(vcx, |v, _| {
            v.items()
                .iter()
                .filter(|i| !matches!(i, crate::ListItem::Header { .. }))
                .count()
                == n
        })
    });
    ui_kit::motion::testing::render_frame(vcx);
    (e, view, vcx, ids)
}

fn has_item(vcx: &mut VisualTestContext, ctx: &str, item: &str) -> bool {
    bounds_of(vcx, &format!("{ctx}-menu-{item}")).is_some()
}

#[gpui::test]
fn right_click_and_the_more_button_open_the_same_thread_menu(cx: &mut TestAppContext) {
    let _r = ui_kit::motion::testing::reduced_motion_override(true);
    let (_e, _view, vcx, ids) = listed(cx, 2);
    let id = ids[0].0;
    let ctx = format!("thread-ctx-{id}");
    let row = bounds_of(vcx, &format!("thr-row-{id}")).expect("the row is painted");
    assert!(!has_item(vcx, &ctx, "thread-ctx-rename"), "closed at first");

    // Right click.
    vcx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    for item in [
        "thread-ctx-pin",
        "thread-ctx-rename",
        "thread-ctx-archive",
        "thread-ctx-delete",
    ] {
        assert!(
            has_item(vcx, &ctx, item),
            "{item} is in the right-click menu"
        );
    }
    gpui_close(vcx);

    // The `⋯` button shows with the pointer over the row and opens the very same menu.
    vcx.simulate_mouse_move(row.center(), None, Modifiers::none());
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    let more = bounds_of(vcx, &format!("thr-{id}-more")).expect("⋯ shows on hover");
    vcx.simulate_click(more.center(), Modifiers::none());
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    for item in [
        "thread-ctx-pin",
        "thread-ctx-rename",
        "thread-ctx-archive",
        "thread-ctx-delete",
    ] {
        assert!(has_item(vcx, &ctx, item), "{item} is in the ⋯ menu");
    }
    click_id(vcx, &format!("{ctx}-menu-thread-ctx-archive"));
}

fn gpui_close(vcx: &mut VisualTestContext) {
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
}

/// The «Historial» lists a thread whose tab was closed and a click on its row reopens it through
/// the same `ChatEvent::OpenThread` path as the sidebar rows.
#[gpui::test]
fn history_lists_a_closed_thread_and_a_row_click_reopens_it(cx: &mut TestAppContext) {
    let _r = ui_kit::motion::testing::reduced_motion_override(true);
    let e = env(cx, FakeFactory::silent());
    let id = e
        .store
        .create_thread(ThreadSpec::new(e.project(), AgentKind::ClaudeCode))
        .unwrap()
        .id;
    let hub = e.hub;
    // Closing a tab of the thread is what feeds the "reopen last closed" stack.
    hub.update(cx, |h, _| h.unregister_tab(id));
    assert_eq!(cx.update(|cx| hub.read(cx).last_closed()), Some(id));

    let events = Rc::new(RefCell::new(Vec::<ChatEvent>::new()));
    let log = events.clone();
    let sub = cx.update(|cx| {
        cx.subscribe(&hub, move |_, ev: &ChatEvent, _| {
            log.borrow_mut().push(ev.clone())
        })
    });
    std::mem::forget(sub);

    let hub2 = hub;
    let (view, vcx) = cx.add_window_view(move |_, cx| {
        ThreadListView::new(hub2, Theme::dark(), WidthClass::Regular, cx)
    });
    vcx.simulate_resize(size(px(340.0), px(600.0)));
    view.update(vcx, |v, cx| v.open_history(cx));
    settle(vcx, "historial listed the closed thread", |vcx| {
        view.read_with(vcx, |v, _| {
            v.history_hits()
                .is_some_and(|l| l.iter().any(|h| h.thread.id == id))
        })
    });
    ui_kit::motion::testing::render_frame(vcx);

    let row = bounds_of(vcx, &format!("hist-row-{}", id.0)).expect("history row painted");
    vcx.simulate_click(row.center(), Modifiers::none());
    vcx.run_until_parked();
    assert!(
        events
            .borrow()
            .iter()
            .any(|ev| matches!(ev, ChatEvent::OpenThread(t) if *t == id)),
        "the row click reopens the thread"
    );
    assert!(
        view.read_with(vcx, |v, _| v.is_history_open()),
        "the historial stays open behind the reopened chat"
    );
}

#[gpui::test]
fn an_archived_row_leaves_and_the_rest_close_the_gap_then_the_list_is_idle(
    cx: &mut TestAppContext,
) {
    let _r = ui_kit::motion::testing::reduced_motion_override(false);
    let _clock = ui_kit::motion::testing::freeze_clock();
    let (e, view, vcx, ids) = listed(cx, 3);
    ui_kit::motion::testing::assert_idle(vcx);
    // Newest first: ids[0] is the last row; the middle one is archived.
    let last = format!("thr-row-{}", ids[0].0);
    let before = bounds_of(vcx, &last).expect("last row painted");
    let hub = e.hub;
    let gone = ids[1];
    vcx.update(|_, cx| hub.update(cx, |h, cx| h.archive_thread(gone, cx)));
    settle(vcx, "the archive reached the list", |vcx| {
        view.read_with(vcx, |v, _| {
            v.items().iter().all(|i| i.key() != ItemKey::Thread(gone))
        })
    });
    let probe = ui_kit::motion::testing::FrameProbe::start();
    ui_kit::motion::testing::render_frame(vcx);
    assert!(
        probe.requested() > 0,
        "the exit and the glide ask for frames"
    );
    ui_kit::motion::testing::advance(std::time::Duration::from_secs(2));
    ui_kit::motion::testing::render_frame(vcx);
    ui_kit::motion::testing::settle(vcx);
    let after = bounds_of(vcx, &last).expect("last row still painted");
    assert!(
        f32::from(before.origin.y) - f32::from(after.origin.y) >= 40.0,
        "the last row moved up into the gap: {before:?} -> {after:?}"
    );
    ui_kit::motion::testing::assert_idle(vcx);
}
