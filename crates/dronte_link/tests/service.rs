#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Real named-pipe tests of the Selachi server: hello/ping/unknown messages, list_targets,
//! send_attachment (local and cancelled production), new_chat, the UI timeout, clean stop and the
//! 16-connection cap. Unique test pipe names (never the user's).
#![cfg(windows)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dronte_link::pipe::connect;
use dronte_link::{
    Attachment, ContextEnvironment, Envelope, Environment, FocusContext, LinkConfig, LinkService,
    Message, Target,
};

#[path = "service/support.rs"]
mod support;
use support::*;

#[test]
fn hello_ping_and_unknown_messages_over_the_real_pipe() {
    let host: SharedHost = Arc::new(Mutex::new(FakeHost::default()));
    let service = start("hello", Arc::clone(&host));
    let path = service.server_pipe().to_string();

    // Normal client: hello -> hello_ack, ping -> pong, unknown-but-known type -> invalid_message.
    let mut conn = connect(&path).expect("connect");
    conn.send(&hello("h1", "dronte")).unwrap();
    match conn.receive().unwrap().unwrap() {
        Envelope {
            id,
            kind: Message::HelloAck { app, version, pid },
            ..
        } => {
            assert_eq!(id, "h1");
            assert_eq!(app, "selachi");
            assert!(!version.is_empty());
            assert_eq!(pid, std::process::id());
        }
        other => panic!("expected hello_ack, got {other:?}"),
    }
    conn.send(&Envelope::new("p1", Message::Ping)).unwrap();
    assert_eq!(
        conn.receive().unwrap().unwrap(),
        Envelope::new("p1", Message::Pong)
    );
    conn.send(&Envelope::new("u1", Message::Targets { targets: vec![] }))
        .unwrap();
    expect_error(conn.receive().unwrap().unwrap(), "invalid_message");
    // The connection stays usable after an invalid message, like Dronte's server.
    conn.send(&Envelope::new("p2", Message::Ping)).unwrap();
    assert_eq!(
        conn.receive().unwrap().unwrap(),
        Envelope::new("p2", Message::Pong)
    );
    drop(conn);

    // Raw client with an unknown message type (not even a variant of this build).
    let (mut tx, mut rx) = raw_client(&path);
    raw_send(
        &mut tx,
        r#"{"v":1,"id":"x1","type":"hello","app":"dronte","version":"1.1.0","pid":1}"#,
    );
    assert!(matches!(
        raw_receive(&mut rx).kind,
        Message::HelloAck { .. }
    ));
    raw_send(
        &mut tx,
        r#"{"v":1,"id":"x2","type":"from_the_future","payload":{}}"#,
    );
    expect_error(raw_receive(&mut rx), "invalid_message");
    drop((tx, rx));

    // First message must be hello: anything else answers invalid_message and closes.
    let (mut tx, mut rx) = raw_client(&path);
    raw_send(&mut tx, r#"{"v":1,"id":"z1","type":"ping"}"#);
    expect_error(raw_receive(&mut rx), "invalid_message");
    assert!(raw_closed(&mut rx), "connection must close");

    // A different major version is reported as version_mismatch and closes.
    let (mut tx, mut rx) = raw_client(&path);
    raw_send(
        &mut tx,
        r#"{"v":2,"id":"v2","type":"hello","app":"dronte","version":"9.0.0","pid":1}"#,
    );
    let err = raw_receive(&mut rx);
    expect_error(err, "version_mismatch");
    assert!(raw_closed(&mut rx), "connection must close");

    service.stop();
}

#[test]
fn list_targets_send_attachment_new_chat_and_production_cancel() {
    let host: SharedHost = Arc::new(Mutex::new(FakeHost {
        targets: vec![
            Target {
                id: "chat-1".into(),
                title: "Revisar pedidos".into(),
                project: "facturacion".into(),
                agent: "opencode".into(),
                focused: true,
            },
            Target {
                id: "chat-2".into(),
                title: "Consulta rápida".into(),
                project: String::new(),
                agent: String::new(),
                focused: false,
            },
        ],
        ..FakeHost::default()
    }));
    let service = start("flow", Arc::clone(&host));
    let mut conn = connect(service.server_pipe()).expect("connect");
    conn.send(&hello("h1", "dronte")).unwrap();
    assert!(matches!(
        conn.receive().unwrap().unwrap().kind,
        Message::HelloAck { .. }
    ));

    // list_targets -> targets
    conn.send(&Envelope::new("t1", Message::ListTargets))
        .unwrap();
    match conn.receive().unwrap().unwrap() {
        Envelope {
            id,
            kind: Message::Targets { targets },
            ..
        } => {
            assert_eq!(id, "t1");
            assert_eq!(targets, host.lock().unwrap().targets);
        }
        other => panic!("expected targets, got {other:?}"),
    }

    // send_attachment local -> ack and the host received it untouched
    let local = Attachment {
        query: "SELECT id, nombre FROM clientes WHERE activo = 1".into(),
        engine: "mysql".into(),
        columns: vec!["id".into(), "nombre".into()],
        rows: vec![
            vec![Some("1".into()), Some("Ana".into())],
            vec![Some("2".into()), None],
        ],
        note: Some("Solo clientes activos".into()),
        environment: Environment::Local,
    };
    conn.send(&Envelope::new(
        "a1",
        Message::SendAttachment {
            target: "chat-1".into(),
            attachment: local.clone(),
        },
    ))
    .unwrap();
    match conn.receive().unwrap().unwrap() {
        Envelope {
            id,
            kind: Message::Ack { detail },
            ..
        } => {
            assert_eq!(id, "a1");
            assert_eq!(detail.as_deref(), Some("adjunto recibido en el borrador"));
        }
        other => panic!("expected ack, got {other:?}"),
    }
    assert_eq!(
        host.lock().unwrap().attachments,
        vec![("chat-1".to_string(), local.clone())]
    );

    // send_attachment production cancelled by the user -> permission_denied
    let production = Attachment {
        query: "SELECT count(*) FROM pedidos".into(),
        engine: "postgresql".into(),
        columns: vec!["count".into()],
        rows: vec![vec![Some("42".into())]],
        note: None,
        environment: Environment::Production,
    };
    conn.send(&Envelope::new(
        "a2",
        Message::SendAttachment {
            target: "chat-1".into(),
            attachment: production,
        },
    ))
    .unwrap();
    expect_error(conn.receive().unwrap().unwrap(), "permission_denied");

    // new_chat -> ack with the new chat id; the host saw prompt and attachment
    conn.send(&Envelope::new(
        "n1",
        Message::NewChat {
            title: "Revisar pedidos".into(),
            project: Some("facturacion".into()),
            agent: Some("claude".into()),
            prompt: Some("Revisa esta consulta".into()),
            attachment: Some(local.clone()),
        },
    ))
    .unwrap();
    match conn.receive().unwrap().unwrap() {
        Envelope {
            id,
            kind: Message::Ack { detail },
            ..
        } => {
            assert_eq!(id, "n1");
            assert_eq!(detail.as_deref(), Some("chat-42"));
        }
        other => panic!("expected ack, got {other:?}"),
    }
    {
        let host = host.lock().unwrap();
        assert_eq!(host.new_chats.len(), 1);
        assert_eq!(host.new_chats[0].title, "Revisar pedidos");
        assert_eq!(host.new_chats[0].project.as_deref(), Some("facturacion"));
        assert_eq!(host.new_chats[0].agent.as_deref(), Some("claude"));
        assert_eq!(host.new_chats[0].attachment, Some(local));
    }

    // context_changed, query_finished and focus are delivered and acked.
    conn.send(&Envelope::new(
        "c1",
        Message::ContextChanged {
            connection_label: "Producción".into(),
            engine: "postgresql".into(),
            environment: ContextEnvironment::Production,
            database: None,
        },
    ))
    .unwrap();
    assert!(matches!(
        conn.receive().unwrap().unwrap().kind,
        Message::Ack { .. }
    ));
    conn.send(&Envelope::new(
        "q1",
        Message::QueryFinished {
            label: "Producción".into(),
            duration_ms: 12_340,
            rows: Some(42),
            ok: true,
            error_masked: None,
        },
    ))
    .unwrap();
    assert!(matches!(
        conn.receive().unwrap().unwrap().kind,
        Message::Ack { .. }
    ));
    conn.send(&Envelope::new(
        "f1",
        Message::Focus {
            context: Some(FocusContext {
                connection_label: Some("Local facturación".into()),
                sql: Some("SELECT * FROM clientes".into()),
            }),
        },
    ))
    .unwrap();
    assert!(matches!(
        conn.receive().unwrap().unwrap().kind,
        Message::Ack { .. }
    ));
    {
        let host = host.lock().unwrap();
        assert_eq!(host.contexts.len(), 1);
        assert_eq!(host.contexts[0].environment, ContextEnvironment::Production);
        assert_eq!(host.notices.len(), 1);
        assert_eq!(host.notices[0].duration_ms, 12_340);
        assert_eq!(host.notices[0].rows, Some(42));
        assert_eq!(host.focuses.len(), 1);
        assert_eq!(
            host.focuses[0].as_ref().and_then(|c| c.sql.as_deref()),
            Some("SELECT * FROM clientes")
        );
    }

    // The host also answers an unknown target as the real app would.
    drop(conn);
    service.stop();
}

#[test]
fn ui_timeout_answers_error_internal() {
    let server = unique_pipe("timeout");
    let dronte = unique_pipe("timeout-absent");
    let mut config = LinkConfig::with_pipes(server, dronte);
    config.ui_timeout = Duration::from_millis(80);
    let service = LinkService::start(config).unwrap();
    // Nobody drains `take_calls()`: the UI never answers.
    let mut conn = connect(service.server_pipe()).unwrap();
    conn.send(&hello("h", "dronte")).unwrap();
    assert!(matches!(
        conn.receive().unwrap().unwrap().kind,
        Message::HelloAck { .. }
    ));
    let started = Instant::now();
    conn.send(&Envelope::new("t", Message::ListTargets))
        .unwrap();
    let reply = conn.receive().unwrap().unwrap();
    assert_eq!(reply.id, "t");
    expect_error(reply, "internal");
    assert!(
        started.elapsed() >= Duration::from_millis(60),
        "should have waited for the UI timeout, took {:?}",
        started.elapsed()
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    service.stop();
}

#[test]
fn stop_unblocks_the_accept_loop_and_frees_the_name() {
    let path = unique_pipe("stop");
    let dronte = unique_pipe("stop-absent");
    let service = LinkService::start(LinkConfig::with_pipes(path.clone(), dronte)).unwrap();
    // An idle client (like Dronte's long-lived detection connection) must not keep the service
    // alive: stop cancels its blocked read too.
    let mut held = connect(&path).unwrap();
    held.send(&hello("h", "dronte")).unwrap();
    assert!(matches!(
        held.receive().unwrap().unwrap().kind,
        Message::HelloAck { .. }
    ));
    let started = Instant::now();
    service.stop();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "stop took {:?}",
        started.elapsed()
    );
    // The held connection was cancelled (its next read fails or sees EOF).
    let _ = held.receive();
    drop(held);
    assert!(!service.dronte_present());
    assert!(connect(&path).is_err(), "pipe must be closed after stop");
    // The name can be taken again.
    let next = LinkService::start(LinkConfig::with_pipes(path, unique_pipe("stop-b"))).unwrap();
    next.stop();
}

#[test]
fn busy_when_more_than_sixteen_connections() {
    let host: SharedHost = Arc::new(Mutex::new(FakeHost::default()));
    let service = start("busy", host);
    let path = service.server_pipe().to_string();
    let mut held = Vec::new();
    for i in 0..16 {
        let mut conn = connect(&path).unwrap();
        conn.send(&hello(&format!("h{i}"), "dronte")).unwrap();
        assert!(matches!(
            conn.receive().unwrap().unwrap().kind,
            Message::HelloAck { .. }
        ));
        held.push(conn);
    }
    let mut extra = connect(&path).unwrap();
    expect_error(extra.receive().unwrap().unwrap(), "busy");
    drop(extra);
    drop(held);
    service.stop();
}
