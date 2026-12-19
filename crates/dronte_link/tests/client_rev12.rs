#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Real named-pipe tests of the on-demand client towards Dronte and of `dronte_present`: a fake
//! Dronte server on a unique test pipe answers hello, open_in_dronte, focus and project_opened;
//! a missing pipe is `DronteAbsent` without flipping presence. Unique test pipe names only.
#![cfg(windows)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dronte_link::pipe::{connect, serve};
use dronte_link::{
    error_codes, ContextEnvironment, EntityIssue, EntityReport, Envelope, LinkConfig, LinkError,
    LinkService, Mention, MentionCard, Message, ProjectLink, SchemaConnection, SchemaDatabase,
    SchemaTable,
};
use futures::StreamExt as _;

#[path = "service/support.rs"]
mod support;
use support::*;

#[test]
fn presence_follows_dronte_hello_and_connection_close() {
    let host: SharedHost = Arc::new(Mutex::new(FakeHost::default()));
    let service = start("presence", host);
    let mut changes = service.presence_changes();
    assert!(!service.dronte_present());
    assert_eq!(futures::executor::block_on(changes.next()), Some(false));

    let mut conn = connect(service.server_pipe()).unwrap();
    conn.send(&hello("h", "dronte")).unwrap();
    assert!(matches!(
        conn.receive().unwrap().unwrap().kind,
        Message::HelloAck { .. }
    ));
    assert!(service.dronte_present());
    assert_eq!(futures::executor::block_on(changes.next()), Some(true));

    // Another app name does not count as Dronte, and does not change the state.
    let mut other = connect(service.server_pipe()).unwrap();
    other.send(&hello("o", "otra")).unwrap();
    assert!(matches!(
        other.receive().unwrap().unwrap().kind,
        Message::HelloAck { .. }
    ));
    drop(other);

    // Closing Dronte's connection marks it absent.
    drop(conn);
    let deadline = Instant::now() + Duration::from_secs(3);
    while service.dronte_present() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!service.dronte_present());
    assert_eq!(futures::executor::block_on(changes.next()), Some(false));
    service.stop();
}

#[test]
fn absent_dronte_pipe_is_reported_without_probing() {
    let host: SharedHost = Arc::new(Mutex::new(FakeHost::default()));
    let service = start("absent", host);
    let mut changes = service.presence_changes();
    assert_eq!(futures::executor::block_on(changes.next()), Some(false));
    let err = service
        .open_in_dronte("SELECT 1", None)
        .expect_err("no Dronte pipe exists");
    assert!(matches!(err, LinkError::DronteAbsent), "{err:?}");
    assert!(!service.dronte_present());
    let err = service.focus().expect_err("no Dronte pipe exists");
    assert!(matches!(err, LinkError::DronteAbsent), "{err:?}");
    let err = service
        .project_opened("facturacion", "C:\\proyectos\\facturacion")
        .expect_err("no Dronte pipe exists");
    assert!(matches!(err, LinkError::DronteAbsent), "{err:?}");
    // No presence flips were published by failed calls while already absent.
    assert!(
        matches!(
            changes.try_recv(),
            Err(futures::channel::mpsc::TryRecvError::Empty)
        ),
        "absent -> absent must not publish a change"
    );
    service.stop();
}

#[test]
fn client_talks_to_a_dronte_style_server() {
    let dronte_pipe = unique_pipe("dronte-server");
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let server = serve(&dronte_pipe, move |conn| {
        let mut said_hello = false;
        while let Some(envelope) = conn.receive()? {
            let Envelope { id, kind, .. } = envelope;
            match kind {
                Message::Hello { app, .. } => {
                    said_hello = true;
                    log.lock().unwrap().push(format!("hello:{app}"));
                    conn.send(&Envelope::new(
                        id,
                        Message::HelloAck {
                            app: "dronte".into(),
                            version: "1.1.0".into(),
                            pid: 4242,
                        },
                    ))?;
                }
                Message::OpenInDronte { sql, connection } if said_hello => {
                    log.lock()
                        .unwrap()
                        .push(format!("open:{sql}:{}", connection.unwrap_or_default()));
                    conn.send(&Envelope::new(
                        id,
                        Message::Ack {
                            detail: Some("recibido por Dronte".into()),
                        },
                    ))?;
                }
                Message::Focus { .. } if said_hello => {
                    log.lock().unwrap().push("focus".into());
                    conn.send(&Envelope::new(id, Message::Ack { detail: None }))?;
                }
                Message::ProjectOpened { name, path } if said_hello => {
                    log.lock().unwrap().push(format!("project:{name}:{path}"));
                    conn.send(&Envelope::new(
                        id,
                        Message::ProjectLink {
                            connection_label: Some("Local facturación".into()),
                            environment: ContextEnvironment::Local,
                            env_file_detected: true,
                        },
                    ))?;
                }
                Message::Ping if said_hello => {
                    log.lock().unwrap().push("ping".into());
                    conn.send(&Envelope::new(id, Message::Pong))?;
                }
                _ => {
                    conn.send_error(&id, error_codes::INVALID_MESSAGE, "unexpected")?;
                }
            }
        }
        Ok(())
    })
    .expect("fake Dronte server starts");

    let service = LinkService::start(LinkConfig::with_pipes(
        unique_pipe("selachi-client"),
        dronte_pipe,
    ))
    .unwrap();
    let mut changes = service.presence_changes();
    assert_eq!(futures::executor::block_on(changes.next()), Some(false));

    service
        .open_in_dronte("SELECT * FROM clientes", Some("Local facturación".into()))
        .expect("open_in_dronte acked");
    assert!(service.dronte_present());
    assert_eq!(futures::executor::block_on(changes.next()), Some(true));

    service.focus().expect("focus acked");

    let link = service
        .project_opened("facturacion", "C:\\proyectos\\facturacion")
        .expect("project_link");
    assert_eq!(
        link,
        ProjectLink {
            connection_label: Some("Local facturación".into()),
            environment: ContextEnvironment::Local,
            env_file_detected: true,
        }
    );

    // Generic request for future briefs (mentions, validate_sql, ...).
    let pong = service.request(Message::Ping).expect("pong");
    assert_eq!(pong, Message::Pong);

    // A request Dronte rejects surfaces as a remote error and still counts as present.
    let pong = service.request(Message::Ping).expect("ping accepted");
    assert_eq!(pong, Message::Pong);
    let err = service
        .request(Message::Targets { targets: vec![] })
        .unwrap_err();
    assert!(
        matches!(&err, LinkError::Remote { code, .. } if code == error_codes::INVALID_MESSAGE),
        "{err:?}"
    );
    assert!(service.dronte_present());

    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            "hello:selachi",
            "open:SELECT * FROM clientes:Local facturación",
            "hello:selachi",
            "focus",
            "hello:selachi",
            "project:facturacion:C:\\proyectos\\facturacion",
            "hello:selachi",
            "ping",
            "hello:selachi",
            "ping",
            "hello:selachi",
        ]
    );

    service.stop();
    server.stop();
}

#[test]
fn client_asks_revision_1_2_requests_to_a_fake_dronte_server() {
    let dronte_pipe = unique_pipe("dronte-rev12");
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let server = serve(&dronte_pipe, move |conn| {
        let mut said_hello = false;
        while let Some(envelope) = conn.receive()? {
            let Envelope { id, kind, .. } = envelope;
            match kind {
                Message::Hello { .. } => {
                    said_hello = true;
                    conn.send(&Envelope::new(
                        id,
                        Message::HelloAck {
                            app: "dronte".into(),
                            version: "1.2.0".into(),
                            pid: 4242,
                        },
                    ))?;
                }
                Message::SchemaTree { connection } if said_hello => {
                    log.lock()
                        .unwrap()
                        .push(format!("schema:{}", connection.unwrap_or_default()));
                    conn.send(&Envelope::new(
                        id,
                        Message::Schema {
                            connections: vec![SchemaConnection {
                                label: "Local facturación".into(),
                                engine: "mysql".into(),
                                environment: ContextEnvironment::Local,
                                databases: vec![SchemaDatabase {
                                    name: "facturacion".into(),
                                    tables: vec![SchemaTable {
                                        name: "clientes".into(),
                                        kind: "table".into(),
                                    }],
                                }],
                            }],
                        },
                    ))?;
                }
                Message::MentionQuery { mention } if said_hello => {
                    log.lock().unwrap().push(format!("mention:{mention:?}"));
                    conn.send(&Envelope::new(
                        id,
                        Message::MentionCards {
                            cards: vec![MentionCard {
                                mention: Mention::Diagram {
                                    table: "clientes".into(),
                                    hops: 1,
                                },
                                title: "Diagrama de clientes".into(),
                                subtitle: Some("local · Local facturación".into()),
                                detail: None,
                                status: None,
                                columns: Vec::new(),
                                rows: Vec::new(),
                                svg: Some("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"20\"/>".into()),
                            }],
                        },
                    ))?;
                }
                Message::CheckEntity {
                    code,
                    language,
                    table,
                    connection,
                } if said_hello => {
                    log.lock().unwrap().push(format!(
                        "entity:{language}:{}:{}:{}",
                        table.unwrap_or_default(),
                        connection.unwrap_or_default(),
                        code.len()
                    ));
                    conn.send(&Envelope::new(
                        id,
                        Message::EntityReport {
                            table: "clientes".into(),
                            issues: vec![EntityIssue {
                                field: "email".into(),
                                kind: "missing_in_db".into(),
                                detail: "la columna no existe".into(),
                            }],
                        },
                    ))?;
                }
                _ => conn.send_error(&id, error_codes::INVALID_MESSAGE, "unexpected")?,
            }
        }
        Ok(())
    })
    .expect("fake Dronte server starts");

    let service = LinkService::start(LinkConfig::with_pipes(
        unique_pipe("selachi-rev12"),
        dronte_pipe,
    ))
    .unwrap();

    let schema = service.schema_tree(None).expect("schema tree");
    assert_eq!(schema.len(), 1);
    assert_eq!(schema[0].label, "Local facturación");
    assert_eq!(schema[0].databases[0].tables[0].name, "clientes");

    let cards = service
        .mention_cards(Mention::Diagram {
            table: "clientes".into(),
            hops: 1,
        })
        .expect("mention cards");
    assert_eq!(cards.len(), 1);
    let svg = cards[0].svg.as_deref().expect("diagram svg");
    assert!(svg.starts_with("<svg"));

    let report = service
        .check_entity(
            "struct Cliente { id: i64 }",
            "rust",
            None,
            Some("Local facturación".into()),
        )
        .expect("entity report");
    assert_eq!(
        report,
        EntityReport {
            table: "clientes".into(),
            issues: vec![EntityIssue {
                field: "email".into(),
                kind: "missing_in_db".into(),
                detail: "la columna no existe".into(),
            }],
        }
    );

    assert_eq!(
        seen.lock().unwrap().as_slice(),
        [
            "schema:",
            "mention:Diagram { table: \"clientes\", hops: 1 }",
            "entity:rust::Local facturación:26",
        ]
    );

    service.stop();
    server.stop();
}
