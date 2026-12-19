use super::dronte_fake::*;
use super::*;
use std::sync::atomic::Ordering;
use ui_kit::testing;

#[gpui::test]
fn mini_table_sorts_copies_tsv_shows_null_and_opens_in_dronte(cx: &mut TestAppContext) {
    let _guard = TABLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let e = env(cx, FakeFactory::silent());
    let (_view, vcx, _rt) = thread_view(cx, &e);
    let file = e
        .project()
        .join("dronte")
        .join("attachments")
        .join("2026-12-19-0.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, dronte_sample_markdown(3, 2)).unwrap();
    let view = _view;
    let events: Rc<RefCell<Vec<crate::hub::ChatEvent>>> = Rc::default();
    let log = events.clone();
    let sub = vcx.update(|_, cx| {
        cx.subscribe(&e.hub, move |_, ev: &crate::hub::ChatEvent, _| {
            log.borrow_mut().push(ev.clone())
        })
    });
    view.update(vcx, |v, cx| {
        v.send("mira el resultado".into(), vec![file], cx)
    });
    settle(vcx, "user row with mini table", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        view.read_with(vcx, |v, _| {
            v.rows
                .iter()
                .any(|r| matches!(r.kind, crate::rows::RowKind::User { .. }))
        })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    let tag = "2026-12-19-0";
    assert!(testing::bounds_of(vcx, &format!("dronte-mini-table-{tag}")).is_some());
    assert!(testing::bounds_of(vcx, &format!("dronte-mini-null-{tag}-0-1")).is_some());
    // Natural order is 0,1,2; clicking id sorts ascending numerically (1,2,10 -> rows 2,0,1).
    testing::click_id(vcx, &format!("dronte-mini-head-{tag}-0"));
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, _| v.test_table_state(tag).unwrap().order),
        vec![2, 1, 0]
    );
    testing::click_id(vcx, &format!("dronte-mini-head-{tag}-0"));
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, _| v.test_table_state(tag).unwrap().order),
        vec![0, 1, 2]
    );
    // Copy TSV.
    testing::click_id(vcx, &format!("dronte-mini-copy-{tag}"));
    vcx.run_until_parked();
    let clip = vcx.read_from_clipboard().expect("clipboard");
    let text = clip.text().unwrap_or_default();
    assert_eq!(text, "col0\tcol1\n30\tNULL\n20\tr1c1\n10\tr2c1");
    // Without Dronte presence the button is disabled and emits nothing.
    testing::click_id(vcx, &format!("dronte-mini-open-{tag}"));
    vcx.run_until_parked();
    assert!(
        !events
            .borrow()
            .iter()
            .any(|ev| matches!(ev, crate::hub::ChatEvent::OpenInDronte { .. }))
    );
    // With Dronte present it emits OpenInDronte with the query of the attachment.
    vcx.update(|_, cx| {
        let p = crate::dronte::DrontePresence::new();
        p.set(true);
        cx.set_global(p);
    });
    view.update(vcx, |_, cx| cx.notify());
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    testing::click_id(vcx, &format!("dronte-mini-open-{tag}"));
    vcx.run_until_parked();
    assert!(
        events.borrow().iter().any(|ev| matches!(
            ev,
            crate::hub::ChatEvent::OpenInDronte { sql, .. } if sql == "SELECT * FROM clientes"
        )),
        "OpenInDronte emitted: {:?}",
        events.borrow()
    );
    drop(sub);
}

#[gpui::test]
fn mini_table_50_by_20_parses_and_sorts_once_not_per_frame(cx: &mut TestAppContext) {
    let _guard = TABLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let e = env(cx, FakeFactory::silent());
    let (view, vcx, _rt) = thread_view(cx, &e);
    let file = e
        .project()
        .join("dronte")
        .join("attachments")
        .join("big-50x20.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, dronte_sample_markdown(50, 20)).unwrap();
    view.update(vcx, |v, cx| v.send("grande".into(), vec![file], cx));
    settle(vcx, "big table painted", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        view.read_with(vcx, |v, _| {
            v.rows
                .iter()
                .any(|r| matches!(r.kind, crate::rows::RowKind::User { .. }))
        })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    let tag = "big-50x20";
    assert!(testing::bounds_of(vcx, &format!("dronte-mini-table-{tag}")).is_some());
    let parses = crate::dronte_table::PARSE_COUNT.load(Ordering::Relaxed);
    let sorts = crate::dronte_table::SORT_COUNT.load(Ordering::Relaxed);
    for _ in 0..4 {
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
    }
    assert_eq!(
        crate::dronte_table::PARSE_COUNT.load(Ordering::Relaxed),
        parses
    );
    assert_eq!(
        crate::dronte_table::SORT_COUNT.load(Ordering::Relaxed),
        sorts
    );
    testing::click_id(vcx, &format!("dronte-mini-head-{tag}-0"));
    vcx.run_until_parked();
    assert_eq!(
        crate::dronte_table::SORT_COUNT.load(Ordering::Relaxed),
        sorts + 1
    );
    for _ in 0..3 {
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
    }
    assert_eq!(
        crate::dronte_table::SORT_COUNT.load(Ordering::Relaxed),
        sorts + 1
    );
    assert_eq!(
        view.read_with(vcx, |v, _| v.test_table_state(tag).unwrap().order.len()),
        50
    );
}

#[gpui::test]
fn sql_block_dot_states_and_one_request_per_block(cx: &mut TestAppContext) {
    let e = env(
        cx,
        FakeFactory::new(|_, _| {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: "```sql\nSELECT ok FROM t;\n```\n\n```sql\nSELECT warn FROM t;\n```\n\n```sql\nSELECT bad FROM t;\n```\n\n```sql\nSELECT ??? FROM t;\n```\n".into(),
                    delta: false,
                }),
                Step::now(AgentEvent::Status(AgentStatus::Done)),
            ]
        }),
    );
    let (service, fake) = spawn_fake_dronte("sql");
    let (view, vcx, _rt) = thread_view(cx, &e);
    install_dronte(vcx, service, true);
    let sqls = [
        "SELECT ok FROM t;",
        "SELECT warn FROM t;",
        "SELECT bad FROM t;",
        "SELECT ??? FROM t;",
    ];
    for sql in sqls {
        crate::dronte_sql::forget_sql(sql);
    }
    view.update(vcx, |v, cx| v.send("valida".into(), vec![], cx));
    settle(vcx, "sql rows", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        view.read_with(vcx, |v, _| {
            v.rows
                .iter()
                .any(|r| matches!(r.kind, crate::rows::RowKind::Text { .. }))
        })
    });
    settle(vcx, "sql validations", |vcx| {
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        fake.count("validate") >= 4
            && sqls.iter().all(|sql| {
                crate::dronte_sql::cached_sql(sql)
                    .is_some_and(|c| !matches!(c, crate::dronte_sql::SqlCheck::Pending))
            })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    let dot = |sql: &str| format!("sql-dot-{:x}", crate::dronte_sql::sql_hash(sql));
    assert!(
        testing::bounds_of(vcx, &dot(sqls[0])).is_some(),
        "green ok dot"
    );
    assert!(
        testing::bounds_of(vcx, &dot(sqls[1])).is_some(),
        "amber warning dot"
    );
    assert!(
        testing::bounds_of(vcx, &dot(sqls[2])).is_some(),
        "red error dot"
    );
    assert!(
        testing::bounds_of(vcx, &dot(sqls[3])).is_none(),
        "unknown has no dot"
    );
    assert_eq!(fake.count("validate"), 4);
    // Repaints do not ask again.
    for _ in 0..4 {
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
    }
    assert_eq!(
        fake.count("validate"),
        4,
        "one request per block, never in a loop"
    );
    assert!(matches!(
        crate::dronte_sql::cached_sql(sqls[1]),
        Some(crate::dronte_sql::SqlCheck::Ready(
            crate::dronte::SqlStatus::Warning,
            _
        ))
    ));
}
