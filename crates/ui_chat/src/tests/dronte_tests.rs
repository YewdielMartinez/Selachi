//! Dronte hooks of the chat UI: «Abrir en Dronte» on SQL code blocks (disabled without Dronte)
//! and the Dronte attachment chip / production strip of the composer.

use super::*;
use crate::dronte::DrontePresence;
use crate::hub::ChatEvent;
use crate::rows::RowKind;
use ui_kit::testing;

fn sql_script() -> Arc<FakeFactory> {
    FakeFactory::new(|_, _| {
        vec![
            Step::now(AgentEvent::Status(AgentStatus::Working)),
            Step::now(AgentEvent::Text {
                text: "Mira esta consulta:\n\n```sql\nSELECT id FROM clientes;\n```\n".into(),
                delta: false,
            }),
            Step::now(AgentEvent::Status(AgentStatus::Done)),
        ]
    })
}

#[gpui::test]
fn open_in_dronte_is_disabled_without_dronte_and_emits_event_with_it(cx: &mut TestAppContext) {
    let e = env(cx, sql_script());
    let (view, vcx, rt) = thread_view(cx, &e);
    let events: Rc<RefCell<Vec<ChatEvent>>> = Rc::default();
    let log = events.clone();
    let _sub = vcx.update(|_, cx| {
        cx.subscribe(&e.hub, move |_, ev: &ChatEvent, _| {
            log.borrow_mut().push(ev.clone())
        })
    });
    view.update(vcx, |v, cx| v.send("dame sql".into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    settle(vcx, "rows", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        view.read_with(vcx, |v, _| {
            v.rows
                .iter()
                .any(|r| matches!(r.kind, RowKind::Text { .. }))
        })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(
        testing::bounds_of(vcx, "md-dronte").is_some(),
        "the SQL block shows «Abrir en Dronte»"
    );

    // Without Dronte (no presence flag yet): the button is painted disabled and does nothing.
    testing::click_id(vcx, "md-dronte");
    vcx.run_until_parked();
    assert!(
        !events
            .borrow()
            .iter()
            .any(|ev| matches!(ev, ChatEvent::OpenInDronte { .. })),
        "a disabled «Abrir en Dronte» must not emit anything"
    );

    // Dronte present: the same button emits OpenInDronte with the SQL and the chat's folder.
    let presence = DrontePresence::new();
    presence.set(true);
    vcx.update(|_, cx| cx.set_global(presence));
    view.update(vcx, |_, cx| cx.notify());
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    testing::click_id(vcx, "md-dronte");
    vcx.run_until_parked();
    let got = events.borrow().clone();
    assert!(
        got.iter().any(|ev| matches!(
            ev,
            ChatEvent::OpenInDronte { sql, root }
                if sql == "SELECT id FROM clientes;"
                    && root.as_deref() == Some(e.project().as_path())
        )),
        "expected OpenInDronte with the SQL and the project folder, got {got:?}"
    );
}

#[gpui::test]
fn dronte_chip_and_production_strip_render_and_clear(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, _events) = composer(cx, &e);
    let file = e.dir.path().join("dronte-adjunto.md");
    std::fs::write(&file, "# Resultado").unwrap();
    c.update(vcx, |c, cx| {
        c.add_dronte_attachment(file.clone(), "Dronte · 2 filas", cx)
    });
    vcx.run_until_parked();
    assert_eq!(
        c.read_with(vcx, |c, _| c.attachments().to_vec()),
        vec![file.clone()]
    );
    assert_eq!(
        c.read_with(vcx, |c, _| c.dronte_chip_label(&file).map(str::to_string))
            .as_deref(),
        Some("Dronte · 2 filas")
    );
    assert!(
        testing::bounds_of(vcx, "dronte-attach-chip").is_some(),
        "the Dronte chip is painted"
    );

    // Production strip: appears with the alias, goes away with None.
    assert!(testing::bounds_of(vcx, "dronte-production-strip").is_none());
    c.update(vcx, |c, cx| c.set_dronte_production(Some("Producción"), cx));
    vcx.run_until_parked();
    assert_eq!(
        c.read_with(vcx, |c, _| c.dronte_production().map(str::to_string))
            .as_deref(),
        Some("Dronte: producción · Producción")
    );
    assert!(testing::bounds_of(vcx, "dronte-production-strip").is_some());
    c.update(vcx, |c, cx| c.set_dronte_production(None, cx));
    vcx.run_until_parked();
    assert_eq!(
        c.read_with(vcx, |c, _| c.dronte_production().map(str::to_string)),
        None
    );
    assert!(testing::bounds_of(vcx, "dronte-production-strip").is_none());

    // Removing the attachment removes its Dronte chip metadata too.
    testing::click_id(vcx, &format!("attach-x-{}", file.display()));
    vcx.run_until_parked();
    assert!(c.read_with(vcx, |c, _| c.attachments().is_empty()));
    assert_eq!(
        c.read_with(vcx, |c, _| c.dronte_chip_label(&file).map(str::to_string)),
        None
    );
}

#[test]
fn sql_languages_offer_open_in_dronte() {
    for lang in [
        "sql",
        "mysql",
        "postgresql",
        "tsql",
        "sqlite",
        "SQL",
        "mysql extra",
    ] {
        assert!(crate::dronte_sql_block(Some(lang)), "{lang}");
    }
    for lang in ["rust", "bash", "python", "", "plsql", "sql-server"] {
        assert!(!crate::dronte_sql_block(Some(lang)), "{lang}");
    }
    assert!(!crate::dronte_sql_block(None));
}

fn event_log(
    vcx: &mut gpui::VisualTestContext,
    hub: &Entity<ChatHub>,
) -> Rc<RefCell<Vec<ChatEvent>>> {
    let events: Rc<RefCell<Vec<ChatEvent>>> = Rc::default();
    let log = events.clone();
    let _sub = vcx.update(|_, cx| {
        cx.subscribe(hub, move |_, ev: &ChatEvent, _| {
            log.borrow_mut().push(ev.clone())
        })
    });
    std::mem::forget(_sub);
    events
}

fn script_with(md: &str) -> Arc<FakeFactory> {
    let md = md.to_string();
    FakeFactory::new(move |_, _| {
        vec![
            Step::now(AgentEvent::Status(AgentStatus::Working)),
            Step::now(AgentEvent::Text {
                text: md.clone(),
                delta: false,
            }),
            Step::now(AgentEvent::Status(AgentStatus::Done)),
        ]
    })
}

fn render_text_thread(
    cx: &mut TestAppContext,
    md: &str,
) -> (Env, Entity<ChatView>, gpui::VisualTestContext) {
    let e = env(cx, script_with(md));
    let (view, vcx, rt) = thread_view(cx, &e);
    view.update(vcx, |v, cx| v.send("mira esto".into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    settle(vcx, "rows", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        view.read_with(vcx, |v, _| {
            v.rows
                .iter()
                .any(|r| matches!(r.kind, RowKind::Text { .. }))
        })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    (e, view, vcx.clone())
}

#[gpui::test]
fn entity_report_card_shows_differences_matches_and_sends_to_draft(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (view, vcx, _rt) = thread_view(cx, &e);
    let report = crate::dronte::DronteReport {
        table: "clientes".into(),
        issues: vec![
            crate::dronte::DronteIssue {
                field: "email".into(),
                kind: "missing_in_db".into(),
                detail: "la columna no existe en la tabla".into(),
            },
            crate::dronte::DronteIssue {
                field: "nombre".into(),
                kind: "nullability".into(),
                detail: "NULL en la base, no opcional en la entidad".into(),
            },
        ],
    };
    assert_eq!(report.headline(), "clientes · 2 diferencias");
    assert_eq!(
        crate::dronte::issue_kind_label("missing_in_db"),
        "Falta en la base"
    );
    assert_eq!(
        crate::dronte::issue_kind_label("type_mismatch"),
        "Tipo distinto"
    );
    view.update(vcx, |v, cx| v.set_dronte_report(report.clone(), cx));
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(
        testing::bounds_of(vcx, "dronte-report").is_some(),
        "the report card is painted"
    );

    testing::click_id(vcx, "dronte-report-send");
    vcx.run_until_parked();
    let draft = view.read_with(vcx, |v, cx| v.composer().read(cx).text(cx));
    assert!(
        draft.contains("Comprobación de entidad · `clientes`"),
        "{draft}"
    );
    assert!(
        draft.contains("Falta en la base") && draft.contains("email"),
        "{draft}"
    );
    assert!(draft.contains("Nulabilidad distinta"), "{draft}");
    assert!(
        !draft.contains("```"),
        "the report is plain Markdown, not sent"
    );

    // An entity that matches its table says «Coincide con <tabla>».
    let clean = crate::dronte::DronteReport {
        table: "pedidos".into(),
        issues: Vec::new(),
    };
    assert!(clean.matches());
    assert_eq!(clean.headline(), "Coincide con pedidos");
    assert!(
        clean
            .to_markdown()
            .contains("coincide con la tabla `pedidos`")
    );
    view.update(vcx, |v, cx| v.set_dronte_report(clean, cx));
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "dronte-report").is_some());
    testing::click_id(vcx, "dronte-report-close");
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.dronte_report().is_none()));
}

#[gpui::test]
fn code_block_menu_emits_create_task_and_check_entity(cx: &mut TestAppContext) {
    // SQL block: «Crear tarea con esta query».
    let md = "```sql\nSELECT id FROM clientes;\n```\n";
    let (e, view, mut vcx) = render_text_thread(cx, md);
    let events = event_log(&mut vcx, &e.hub);
    let key = view.read_with(&vcx, |v, _| {
        v.rows
            .iter()
            .find(|r| matches!(r.kind, RowKind::Text { .. }))
            .map(|r| r.key.clone())
            .expect("text row")
    });
    let base = crate::row_view::row_id(&key);
    assert!(testing::bounds_of(&mut vcx, "md-more").is_some());
    testing::click_id(&mut vcx, "md-more");
    ui_kit::motion::testing::render_frame(&mut vcx);
    let item = format!("md-more-ctx-{base}-0-menu-code-task");
    assert!(
        testing::bounds_of(&mut vcx, &item).is_some(),
        "{item} is in the block menu"
    );
    testing::click_id(&mut vcx, &item);
    let got = events.borrow().clone();
    assert!(
        got.iter().any(|ev| matches!(
            ev,
            ChatEvent::CreateTaskWithQuery { sql, root }
                if sql.contains("SELECT id FROM clientes;")
                    && root.as_deref() == Some(e.project().as_path())
        )),
        "expected CreateTaskWithQuery, got {got:?}"
    );

    // Rust struct block: «Comprobar contra la base (Dronte)».
    let md = "```rust\nstruct Cliente {\n    id: i64,\n}\n```\n";
    let (e, view, mut vcx) = render_text_thread(cx, md);
    let events = event_log(&mut vcx, &e.hub);
    let key = view.read_with(&vcx, |v, _| {
        v.rows
            .iter()
            .find(|r| matches!(r.kind, RowKind::Text { .. }))
            .map(|r| r.key.clone())
            .expect("text row")
    });
    let base = crate::row_view::row_id(&key);
    testing::click_id(&mut vcx, "md-more");
    ui_kit::motion::testing::render_frame(&mut vcx);
    let item = format!("md-more-ctx-{base}-0-menu-code-entity");
    assert!(
        testing::bounds_of(&mut vcx, &item).is_some(),
        "{item} is in the block menu"
    );
    testing::click_id(&mut vcx, &item);
    let got = events.borrow().clone();
    assert!(
        got.iter().any(|ev| matches!(
            ev,
            ChatEvent::CheckEntity { code, language, root }
                if language == "rust"
                    && code.contains("struct Cliente")
                    && root.as_deref() == Some(e.project().as_path())
        )),
        "expected CheckEntity, got {got:?}"
    );
}

#[gpui::test]
fn diagram_card_renders_svg_zooms_in_a_viewer_and_opens_in_dronte(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (view, vcx, _rt) = thread_view(cx, &e);
    let events = event_log(vcx, &e.hub);
    let presence = DrontePresence::new();
    presence.set(true);
    vcx.update(|_, cx| cx.set_global(presence));

    let dir = tempfile::tempdir().unwrap();
    let svg_path = dir.path().join("diagrama.svg");
    std::fs::write(
        &svg_path,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="120"><rect width="240" height="120" fill="#222"/></svg>"##,
    )
    .unwrap();
    let diagram = crate::dronte::DronteDiagram {
        table: "clientes".into(),
        title: Some("Diagrama de clientes".into()),
        subtitle: Some("local · Local facturación".into()),
        svg_path,
    };
    view.update(vcx, |v, cx| v.set_dronte_diagram(diagram, cx));
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "dronte-diagram").is_some());
    assert!(testing::bounds_of(vcx, "dronte-diagram-image").is_some());
    assert!(!view.read_with(vcx, |v, _| v.diagram_viewer_open()));

    // Click on the image opens the zoom viewer; +/- change the zoom; close hides it.
    testing::click_id(vcx, "dronte-diagram-image");
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.diagram_viewer_open()));
    assert!(testing::bounds_of(vcx, "dronte-diagram-viewer").is_some());
    testing::click_id(vcx, "dronte-diagram-zoom-in");
    testing::click_id(vcx, "dronte-diagram-zoom-out");
    assert!(view.read_with(vcx, |v, _| v.diagram_zoom.unwrap() > 0.0));
    testing::click_id(vcx, "dronte-diagram-viewer-close");
    vcx.run_until_parked();
    assert!(!view.read_with(vcx, |v, _| v.diagram_viewer_open()));

    // «Abrir en Dronte» emits OpenInDronte with SELECT * FROM the table (never executed here).
    testing::click_id(vcx, "dronte-diagram-open");
    let got = events.borrow().clone();
    assert!(
        got.iter().any(|ev| matches!(
            ev,
            ChatEvent::OpenInDronte { sql, root }
                if sql == "SELECT * FROM clientes" && root.is_some()
        )),
        "expected OpenInDronte, got {got:?}"
    );
}

#[gpui::test]
fn dragged_table_inserts_the_mention_and_dronte_chip_creates_a_task(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, events) = composer(cx, &e);
    c.update(vcx, |c, cx| c.add_dragged_table("clientes", cx));
    c.update(vcx, |c, cx| c.add_dragged_table("clientes", cx));
    assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "@clientes ");
    c.update(vcx, |c, cx| c.add_dragged_table("facturas", cx));
    assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "@clientes @facturas ");

    let file = e.dir.path().join("dronte-resultado.md");
    std::fs::write(&file, "# Resultado\n\n```sql\nSELECT 1\n```\n").unwrap();
    c.update(vcx, |c, cx| {
        c.add_dronte_attachment(file.clone(), "Dronte · 1 fila", cx)
    });
    vcx.run_until_parked();
    testing::click_id(vcx, "dronte-attach-task");
    vcx.run_until_parked();
    assert!(
        events
            .borrow()
            .iter()
            .any(|ev| matches!(ev, ComposerEvent::CreateTaskFromAttachment(p) if p == &file)),
        "expected CreateTaskFromAttachment, got {:?}",
        events.borrow()
    );
}
