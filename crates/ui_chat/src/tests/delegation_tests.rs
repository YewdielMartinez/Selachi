//! The delegation block folds to its header and finished delegations can be removed from it.

use super::*;
use crate::lineage::{DelegationRun, RunState};
use chat_core::{ThreadId, ThreadLink, ThreadRecord};

fn child_of(e: &Env, parent: ThreadId, title: &str) -> ThreadRecord {
    let mut spec = ThreadSpec::new(e.project(), AgentKind::Codex);
    spec.title = Some(title.into());
    spec.link = Some(ThreadLink {
        parent_thread_id: Some(parent),
        parent_tab: None,
        depth: 1,
        delegated_by: Some("mcp".into()),
    });
    e.store.create_thread(spec).unwrap()
}

fn run(thread: ThreadId, state: RunState) -> DelegationRun {
    let now = chat_core::now_ms();
    DelegationRun {
        thread,
        state,
        files_changed: 0,
        started_ms: now - 60_000,
        finished_ms: (state != RunState::Running).then_some(now),
        cost_usd: 0.0,
        tokens: 0,
        summary: String::new(),
        task: None,
    }
}

fn repaint(vcx: &mut gpui::VisualTestContext) {
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
}

#[gpui::test]
fn delegations_fold_and_finished_ones_can_be_removed(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::new(|_, _| Vec::new()));
    let (view, vcx, rt) = thread_view(cx, &e);
    let parent = rt.record().id;
    let done = child_of(&e, parent, "Terminada");
    let busy = child_of(&e, parent, "En curso");
    e.hub.update(vcx, |h, cx| {
        h.refresh(cx);
        h.set_delegation_runs(
            vec![
                run(done.id, RunState::Done),
                run(busy.id, RunState::Running),
            ],
            cx,
        );
    });
    settle(vcx, "the hub lists both children", |vcx| {
        e.hub
            .read_with(vcx, |h, _| h.children_of(parent).len() == 2)
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let painted =
        |vcx: &mut gpui::VisualTestContext, id: &str| ui_kit::testing::bounds_of(vcx, id).is_some();
    // gpui keeps the debug bounds of earlier frames, so which rows are shown is read from the view
    let rows =
        |vcx: &mut gpui::VisualTestContext| view.read_with(vcx, |v, _| v.painted_delegations());
    assert_eq!(rows(vcx), vec![done.id, busy.id]);
    // only a finished delegation offers the remove button
    assert!(painted(vcx, &format!("deleg-x-{}", done.id.0)));
    assert!(!painted(vcx, &format!("deleg-x-{}", busy.id.0)));

    // folding hides every row but keeps the header
    ui_kit::testing::click_id(vcx, "deleg-fold");
    repaint(vcx);
    assert!(view.read_with(vcx, |v, _| v.delegations_collapsed()));
    assert!(rows(vcx).is_empty(), "folded: no rows");
    assert!(painted(vcx, "deleg-fold"));
    ui_kit::testing::click_id(vcx, "deleg-fold");
    repaint(vcx);
    assert_eq!(rows(vcx).len(), 2);

    // removing the finished one leaves the running one
    ui_kit::testing::click_id(vcx, &format!("deleg-x-{}", done.id.0));
    repaint(vcx);
    assert_eq!(
        rows(vcx),
        vec![busy.id],
        "only the running delegation stays"
    );
    // the thread itself is kept
    assert_eq!(e.hub.read_with(vcx, |h, _| h.children_of(parent).len()), 2);
}
