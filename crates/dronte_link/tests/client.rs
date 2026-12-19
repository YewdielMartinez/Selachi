#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Real named-pipe tests of the on-demand client towards Dronte and of `dronte_present`: a fake
//! Dronte server on a unique test pipe answers hello, open_in_dronte, focus and project_opened;
//! a missing pipe is `DronteAbsent` without flipping presence. Unique test pipe names only.
#![cfg(windows)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dronte_link::pipe::{connect, serve};
use dronte_link::{
    error_codes, ContextEnvironment, Envelope, LinkConfig, LinkError, LinkService, Mention,
    MentionCandidate, MentionCard, Message, ProjectLink, SqlIssue, SqlStatus,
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
fn client_asks_mentions_rows_and_sql_validation() {
    let dronte_pipe = unique_pipe("dronte-m3-m4");
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let server = serve(&dronte_pipe, move |conn| {
        while let Some(envelope) = conn.receive()? {
            let Envelope { id, kind, .. } = envelope;
            match kind {
                Message::Hello { .. } => {
                    conn.send(&Envelope::new(
                        id,
                        Message::HelloAck {
                            app: "dronte".into(),
                            version: "1.1.0".into(),
                            pid: 1,
                        },
                    ))?;
                }
                Message::MentionComplete { prefix } => {
                    log.lock().unwrap().push(format!("complete:{prefix}"));
                    conn.send(&Envelope::new(
                        id,
                        Message::MentionCandidates {
                            candidates: vec![MentionCandidate {
                                mention: Mention::Table {
                                    name: "clientes".into(),
                                },
                                kind: "table".into(),
                                label: "clientes".into(),
                                detail: Some("local · facturacion".into()),
                            }],
                        },
                    ))?;
                }
                Message::MentionQuery { mention } => {
                    log.lock().unwrap().push(format!("query:{mention:?}"));
                    conn.send(&Envelope::new(
                        id,
                        Message::MentionCards {
                            cards: vec![MentionCard {
                                mention,
                                title: "clientes".into(),
                                subtitle: Some("local · facturacion".into()),
                                detail: Some("id INT, nombre VARCHAR(120)".into()),
                                status: None,
                                columns: Vec::new(),
                                rows: Vec::new(),
                                svg: None,
                            }],
                        },
                    ))?;
                }
                Message::MentionRows { mention, max_rows } => {
                    log.lock().unwrap().push(format!("rows:{max_rows}"));
                    conn.send(&Envelope::new(
                        id,
                        Message::MentionCards {
                            cards: vec![MentionCard {
                                mention,
                                title: "Último resultado".into(),
                                subtitle: None,
                                detail: Some("2 filas".into()),
                                status: None,
                                columns: vec!["id".into(), "nombre".into()],
                                rows: vec![
                                    vec![Some("1".into()), Some("Ana".into())],
                                    vec![Some("2".into()), None],
                                ],
                                svg: None,
                            }],
                        },
                    ))?;
                }
                Message::ValidateSql { sql, connection } => {
                    log.lock()
                        .unwrap()
                        .push(format!("validate:{sql}:{}", connection.unwrap_or_default()));
                    conn.send(&Envelope::new(
                        id,
                        Message::SqlValidation {
                            status: SqlStatus::Warning,
                            issues: vec![SqlIssue {
                                message: "columna desconocida".into(),
                                suggestion: Some("nombre".into()),
                            }],
                        },
                    ))?;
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
        unique_pipe("selachi-m3-m4"),
        dronte_pipe,
    ))
    .unwrap();

    let candidates = service.mention_complete("cli").unwrap();
    assert_eq!(candidates[0].label, "clientes");
    let mention = Mention::Table {
        name: "clientes".into(),
    };
    let card = service.mention_query(&mention).unwrap();
    assert_eq!(card.title, "clientes");
    assert_eq!(card.subtitle.as_deref(), Some("local · facturacion"));
    let rows = service.mention_rows(&Mention::Result, 50).unwrap();
    assert_eq!(rows[0].rows.len(), 2);
    assert_eq!(rows[0].rows[1][1], None);
    let (status, issues) = service
        .validate_sql("SELECT nombre FROM clientes", None)
        .unwrap();
    assert_eq!(status, SqlStatus::Warning);
    assert_eq!(issues[0].suggestion.as_deref(), Some("nombre"));
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            "complete:cli".to_string(),
            "query:Table { name: \"clientes\" }".to_string(),
            "rows:50".to_string(),
            "validate:SELECT nombre FROM clientes:".to_string(),
        ]
    );
    service.stop();
    server.stop();
}
