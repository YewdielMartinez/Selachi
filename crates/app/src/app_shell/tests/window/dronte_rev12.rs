//! Window tests of revision 1.2 (X1/D2/K1/K3 side of Selachi) against a fake Dronte server on a
//! real test pipe: `new_chat` «Desde Dronte» with the linked alias, `check_entity` report card,
//! `mention_query` diagram card with SVG, and a task persisted with the query from a Dronte
//! attachment.

use super::dronte::{
    ask, local_attachment, open_draft, reply, start_link, stop_link, tab_composer, unique_pipe,
    wait_for_chat, wait_until,
};
use super::projects::{add_project, mkdir, rig_db};
use super::*;

use std::sync::Mutex;
use std::time::Duration;

use dronte_link as dl;

#[derive(Default)]
struct Log12 {
    project_opened: Vec<(String, String)>,
    open_in_dronte: Vec<(String, Option<String>)>,
    mention_queries: Vec<dl::Mention>,
    check_entity: Vec<(String, String, Option<String>, Option<String>)>,
}

fn fake_dronte(pipe: &str) -> (dl::pipe::ServerHandle, Arc<Mutex<Log12>>) {
    let log: Arc<Mutex<Log12>> = Arc::default();
    let sink = Arc::clone(&log);
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect width="200" height="100" fill="#1b1b1f"/><text x="12" y="24" fill="#ffffff" font-size="14">clientes</text></svg>"##;
    let server = dl::pipe::serve(pipe, move |conn| {
        while let Some(envelope) = conn.receive()? {
            let dl::Envelope { id, kind, .. } = envelope;
            match kind {
                dl::Message::Hello { .. } => conn.send(&dl::Envelope::new(
                    id,
                    dl::Message::HelloAck {
                        app: "dronte".into(),
                        version: "1.2.0".into(),
                        pid: 4242,
                    },
                ))?,
                dl::Message::ProjectOpened { name, path } => {
                    sink.lock().unwrap().project_opened.push((name, path));
                    conn.send(&dl::Envelope::new(
                        id,
                        dl::Message::ProjectLink {
                            connection_label: Some("Producción".into()),
                            environment: dl::ContextEnvironment::Local,
                            env_file_detected: false,
                        },
                    ))?;
                }
                dl::Message::OpenInDronte { sql, connection } => {
                    sink.lock().unwrap().open_in_dronte.push((sql, connection));
                    conn.send(&dl::Envelope::new(
                        id,
                        dl::Message::Ack {
                            detail: Some("recibido por Dronte".into()),
                        },
                    ))?;
                }
                dl::Message::MentionQuery { mention } => {
                    sink.lock().unwrap().mention_queries.push(mention.clone());
                    let card = match &mention {
                        dl::Mention::Diagram { table, .. } => dl::MentionCard {
                            mention: mention.clone(),
                            title: format!("Diagrama de {table}"),
                            subtitle: Some("local · Producción".into()),
                            detail: None,
                            status: None,
                            columns: Vec::new(),
                            rows: Vec::new(),
                            svg: Some(svg.to_string()),
                        },
                        _ => dl::MentionCard {
                            mention: mention.clone(),
                            title: "clientes".into(),
                            subtitle: Some("local · Producción".into()),
                            detail: Some("Tabla".into()),
                            status: None,
                            columns: Vec::new(),
                            rows: Vec::new(),
                            svg: None,
                        },
                    };
                    conn.send(&dl::Envelope::new(
                        id,
                        dl::Message::MentionCards { cards: vec![card] },
                    ))?;
                }
                dl::Message::CheckEntity {
                    code,
                    language,
                    table,
                    connection,
                } => {
                    sink.lock()
                        .unwrap()
                        .check_entity
                        .push((code, language, table, connection));
                    conn.send(&dl::Envelope::new(
                        id,
                        dl::Message::EntityReport {
                            table: "clientes".into(),
                            issues: vec![dl::EntityIssue {
                                field: "email".into(),
                                kind: "missing_in_code".into(),
                                detail: "VARCHAR(120) no está en la entidad".into(),
                            }],
                        },
                    ))?;
                }
                dl::Message::Focus { .. } => {
                    conn.send(&dl::Envelope::new(id, dl::Message::Ack { detail: None }))?
                }
                _ => conn.send_error(&id, "invalid_message", "unexpected")?,
            }
        }
        Ok(())
    })
    .expect("fake Dronte server starts");
    (server, log)
}

fn load_hub(shell: &Entity<AppShell>, vcx: &mut VisualTestContext) {
    let _guard = super::CHAT_STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.chat.update(cx, |c, cx| c.ensure(cx))));
    wait_for_chat(shell, vcx);
}

fn link_project(
    shell: &Entity<AppShell>,
    vcx: &mut VisualTestContext,
    tmp: &tempfile::TempDir,
) -> PathBuf {
    let project = mkdir(tmp.path(), "facturacion");
    add_project(shell, vcx, &project);
    wait_until(vcx, "the project link", |vcx| {
        vcx.update(|_, cx| shell.read(cx).dronte.links.contains_key(&project))
    });
    project
}

#[gpui::test]
fn new_chat_shows_desde_dronte_with_alias_and_attachment_makes_a_query_task(
    cx: &mut TestAppContext,
) {
    let (shell, vcx) = rig_db(cx, None);
    load_hub(&shell, vcx);
    let tmp = tempfile::tempdir().unwrap();
    let dronte_pipe = unique_pipe("rev12-dronte");
    let (peer, log) = fake_dronte(&dronte_pipe);
    let server = start_link(&shell, vcx, dronte_pipe, "rev12-srv");
    let project = link_project(&shell, vcx, &tmp);
    wait_until(vcx, "dronte present", |vcx| {
        vcx.update(|_, cx| shell.read(cx).dronte.present())
    });

    // new_chat from Dronte: the draft header says «Desde Dronte · Producción» (linked alias).
    let env = reply(
        vcx,
        &ask(
            &server,
            dl::Message::NewChat {
                title: "Revisar pedidos".into(),
                project: Some("facturacion".into()),
                agent: None,
                prompt: Some("Revisa esta consulta".into()),
                attachment: Some(local_attachment()),
            },
        ),
        Duration::from_secs(10),
    );
    assert!(matches!(env.kind, dl::Message::Ack { .. }), "{env:?}");
    let tab = vcx
        .update(|_, cx| shell.read(cx).active_chat_tab(cx))
        .expect("active chat tab");
    let view = tab.read_with(vcx, |t, _| t.view().clone());
    assert_eq!(
        view.read_with(vcx, |v, _| v.dronte_origin().map(str::to_string))
            .as_deref(),
        Some("Desde Dronte · Producción")
    );
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(
        ui_kit::testing::bounds_of(vcx, "dronte-origin").is_some(),
        "the draft header paints «Desde Dronte»"
    );

    // The attachment file carries the alias (never credentials) and the SQL block.
    let tab_id = vcx
        .update(|_, cx| shell.read(cx).active_id())
        .expect("active tab id");
    let composer = tab_composer(&shell, vcx, tab_id);
    let path = composer
        .read_with(vcx, |c, _| c.attachments().first().cloned())
        .expect("attachment in the draft");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("- **Conexión:** Producción"), "{text}");
    assert!(
        text.contains("```sql\nSELECT id, nombre FROM clientes"),
        "{text}"
    );

    // «Crear tarea con esta query» from the Dronte attachment: persisted in the project's Tareas
    // note with its SQL and connection alias.
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.create_task_from_attachment(path.clone(), Some(project.clone()), cx)
        })
    });
    let note = project.join(".selachi").join("notes").join("Tareas.md");
    wait_until(vcx, "the Tareas note", |vcx| {
        vcx.run_until_parked();
        note.is_file()
    });
    let note_text = std::fs::read_to_string(&note).unwrap();
    assert!(
        note_text.contains("- [ ] Revisar SQL: SELECT id, nombre"),
        "{note_text}"
    );
    assert!(
        note_text.contains("```sql conexion:Producci%C3%B3n"),
        "{note_text}"
    );
    assert!(
        note_text.contains("SELECT id, nombre FROM clientes WHERE activo = 1"),
        "{note_text}"
    );

    // «Crear tarea con esta query» from a SQL code block of a chat (ChatEvent emitted by the
    // block menu) adds another task with the host's linked connection for the project.
    let hub = vcx.update(|_, cx| shell.read(cx).chat.read(cx).hub().expect("hub"));
    vcx.update(|_, cx| {
        hub.update(cx, |h, cx| {
            h.emit_event(
                ui_chat::ChatEvent::CreateTaskWithQuery {
                    sql: "SELECT count(*) FROM pedidos".into(),
                    root: Some(project.clone()),
                },
                cx,
            )
        })
    });
    wait_until(vcx, "the SQL block task", |vcx| {
        vcx.run_until_parked();
        std::fs::read_to_string(&note).is_ok_and(|t| t.contains("SELECT count(*) FROM pedidos"))
    });
    let note_text = std::fs::read_to_string(&note).unwrap();
    assert!(
        note_text.contains("- [ ] Revisar SQL: SELECT count(*) FROM pedidos"),
        "{note_text}"
    );
    assert!(
        note_text.contains("```sql conexion:Producci%C3%B3n"),
        "{note_text}"
    );
    assert!(!text.contains("password") && !text.contains("host"));
    assert_eq!(log.lock().unwrap().project_opened.len(), 1);
    stop_link(&shell, vcx);
    peer.stop();
}

#[gpui::test]
fn check_entity_and_diagram_cards_use_the_fake_dronte_server(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    load_hub(&shell, vcx);
    let tmp = tempfile::tempdir().unwrap();
    let dronte_pipe = unique_pipe("rev12-dronte-2");
    let (peer, log) = fake_dronte(&dronte_pipe);
    let _server = start_link(&shell, vcx, dronte_pipe, "rev12-srv-2");
    let project = link_project(&shell, vcx, &tmp);
    wait_until(vcx, "dronte present", |vcx| {
        vcx.update(|_, cx| shell.read(cx).dronte.present())
    });

    let _tab_id = open_draft(&shell, vcx, Some(project.clone()));
    let view = vcx
        .update(|_, cx| shell.read(cx).active_chat_tab(cx))
        .expect("active chat")
        .read_with(vcx, |t, _| t.view().clone());

    // K1: check_entity → report card with the issues and the linked connection.
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.dronte_check_entity(
                "struct Cliente { id: i64 }".into(),
                "rust".into(),
                Some(project.clone()),
                cx,
            )
        })
    });
    wait_until(vcx, "the entity report card", |vcx| {
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| v.dronte_report().is_some())
    });
    let report = view.read_with(vcx, |v, _| v.dronte_report().cloned().unwrap());
    assert_eq!(report.table, "clientes");
    assert_eq!(report.issues.len(), 1);
    assert_eq!(report.issues[0].field, "email");
    assert_eq!(report.issues[0].kind, "missing_in_code");
    assert_eq!(
        log.lock().unwrap().check_entity,
        vec![(
            "struct Cliente { id: i64 }".to_string(),
            "rust".to_string(),
            None,
            Some("Producción".to_string()),
        )]
    );
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(ui_kit::testing::bounds_of(vcx, "dronte-report").is_some());

    // D2: mention_query for @diagrama:clientes → SVG written to disk and card painted.
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.dronte_show_diagram("clientes".into(), Some(project.clone()), cx)
        })
    });
    wait_until(vcx, "the diagram card", |vcx| {
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| v.dronte_diagram().is_some())
    });
    let diagram = view.read_with(vcx, |v, _| v.dronte_diagram().cloned().unwrap());
    let svg = std::fs::read_to_string(&diagram.svg_path).unwrap();
    assert!(svg.starts_with("<svg") && svg.contains("clientes"), "{svg}");
    assert_eq!(
        log.lock().unwrap().mention_queries,
        vec![dl::Mention::Diagram {
            table: "clientes".into(),
            hops: 1,
        }]
    );
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(ui_kit::testing::bounds_of(vcx, "dronte-diagram").is_some());

    // «Abrir en Dronte» on the diagram card opens SELECT * FROM clientes (never executed).
    ui_kit::testing::click_id(vcx, "dronte-diagram-open");
    wait_until(vcx, "open_in_dronte for the diagram", |vcx| {
        vcx.run_until_parked();
        !log.lock().unwrap().open_in_dronte.is_empty()
    });
    assert_eq!(
        log.lock().unwrap().open_in_dronte[0],
        (
            "SELECT * FROM clientes".to_string(),
            Some("Producción".to_string())
        )
    );
    stop_link(&shell, vcx);
    peer.stop();
}
