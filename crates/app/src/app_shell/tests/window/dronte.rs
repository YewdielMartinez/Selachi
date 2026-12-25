//! Window tests of the Dronte bridge inside the shell: a real `LinkService` on unique test pipes
//! (never the user's), the real chat hub and composer, driving `send_attachment`, `new_chat`,
//! the production dialog, the idle state and the setting that opens/closes the pipe.

use super::projects::{add_project, mkdir, rig_db};
use super::*;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use dronte_link as dl;
use dronte_link::pipe::connect;
use ui_kit::testing;

pub(super) fn unique_pipe(tag: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        r"\\.\pipe\selachi-dronte-app-test-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}

pub(super) fn wait_for_chat(shell: &Entity<AppShell>, vcx: &mut VisualTestContext) {
    wait_until(vcx, "the chat store", |vcx| {
        vcx.update(|_, cx| shell.read(cx).chat.read(cx).hub().is_some())
    });
}

pub(super) fn wait_until(
    vcx: &mut VisualTestContext,
    what: &str,
    mut pred: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        vcx.run_until_parked();
        if pred(vcx) {
            return;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Points the link at unique pipes, starts it and returns the server pipe path.
pub(super) fn start_link(
    shell: &Entity<AppShell>,
    vcx: &mut VisualTestContext,
    dronte_pipe: String,
    tag: &str,
) -> String {
    let server = unique_pipe(tag);
    let config = dl::LinkConfig::with_pipes(server.clone(), dronte_pipe);
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.dronte_bridge_mut().set_config(config);
            s.apply_dronte_link(cx);
        })
    });
    server
}

pub(super) fn stop_link(shell: &Entity<AppShell>, vcx: &mut VisualTestContext) {
    vcx.update(|_, cx| shell.update(cx, |s, _| s.dronte_bridge_mut().stop()));
    vcx.run_until_parked();
}

/// A client thread that says `hello`, sends one request and forwards the reply.
pub(super) fn ask(server: &str, kind: dl::Message) -> Receiver<dl::Envelope> {
    let (tx, rx) = std::sync::mpsc::channel();
    let server = server.to_string();
    std::thread::spawn(move || {
        let Ok(mut conn) = connect(&server) else {
            return;
        };
        let hello = dl::Envelope::new(
            "hello-1",
            dl::Message::Hello {
                app: "dronte".into(),
                version: "1.1.0".into(),
                pid: std::process::id(),
            },
        );
        if conn.send(&hello).is_err() {
            return;
        }
        match conn.receive() {
            Ok(Some(dl::Envelope {
                kind: dl::Message::HelloAck { .. },
                ..
            })) => {}
            _ => return,
        }
        if conn.send(&dl::Envelope::new("req-1", kind)).is_err() {
            return;
        }
        if let Ok(Some(reply)) = conn.receive() {
            let _ = tx.send(reply);
        }
    });
    rx
}

pub(super) fn reply(
    vcx: &mut VisualTestContext,
    rx: &Receiver<dl::Envelope>,
    timeout: Duration,
) -> dl::Envelope {
    let end = Instant::now() + timeout;
    loop {
        vcx.run_until_parked();
        match rx.try_recv() {
            Ok(envelope) => return envelope,
            Err(TryRecvError::Empty) => {
                assert!(
                    Instant::now() < end,
                    "timed out waiting for the bridge reply"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TryRecvError::Disconnected) => panic!("bridge client ended without a reply"),
        }
    }
}

pub(super) fn open_draft(
    shell: &Entity<AppShell>,
    vcx: &mut VisualTestContext,
    project: Option<PathBuf>,
) -> TabId {
    let tab_id = vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let hub = s.chat.read(cx).hub().expect("hub ready");
            let start = hub.read(cx).effective_start();
            let handle = hub.update(cx, |h, cx| h.new_thread_tab_with(project, start, cx));
            s.add_handle_tab(handle, window, cx)
        })
    });
    vcx.run_until_parked();
    tab_id
}

pub(super) fn tab_composer(
    shell: &Entity<AppShell>,
    vcx: &mut VisualTestContext,
    tab_id: TabId,
) -> Entity<ui_chat::Composer> {
    let tab = vcx
        .update(|_, cx| {
            shell
                .read(cx)
                .slot(tab_id)
                .and_then(|s| s.handle.downcast::<ui_chat::ChatTab>())
        })
        .expect("chat tab");
    tab.read_with(vcx, |t, cx| t.view().read(cx).composer().clone())
}

pub(super) fn local_attachment() -> dl::Attachment {
    dl::Attachment {
        query: "SELECT id, nombre FROM clientes WHERE activo = 1".into(),
        engine: "mysql".into(),
        columns: vec!["id".into(), "nombre".into()],
        rows: vec![
            vec![Some("1".into()), Some("Ana".into())],
            vec![Some("2".into()), None],
        ],
        note: Some("Solo clientes activos".into()),
        environment: dl::Environment::Local,
    }
}

fn load_hub(shell: &Entity<AppShell>, vcx: &mut VisualTestContext) {
    let _guard = CHAT_STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.chat.update(cx, |c, cx| c.ensure(cx))));
    wait_for_chat(shell, vcx);
    drop(_guard);
}

#[gpui::test]
fn send_attachment_reaches_the_draft_never_sends_and_production_asks(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    load_hub(&shell, vcx);
    let server = start_link(&shell, vcx, unique_pipe("absent"), "attach");
    let tab_id = open_draft(&shell, vcx, None);
    let target = format!("tab-{}", tab_id.as_u64());

    // list_targets: the open draft chat, with a stable id, focused, and its agent.
    let env = reply(
        vcx,
        &ask(&server, dl::Message::ListTargets),
        Duration::from_secs(10),
    );
    match env.kind {
        dl::Message::Targets { targets } => {
            assert_eq!(targets.len(), 1, "{targets:?}");
            assert_eq!(targets[0].id, target);
            assert_eq!(targets[0].title, "Nuevo hilo");
            assert_eq!(targets[0].project, "");
            assert_eq!(targets[0].agent, "claude");
            assert!(targets[0].focused);
        }
        other => panic!("expected targets, got {other:?}"),
    }

    // Local attachment: written under <data>/dronte/attachments, added to the draft, never sent.
    let attachment = local_attachment();
    let env = reply(
        vcx,
        &ask(
            &server,
            dl::Message::SendAttachment {
                target: target.clone(),
                attachment: attachment.clone(),
            },
        ),
        Duration::from_secs(10),
    );
    match env.kind {
        dl::Message::Ack { detail } => {
            assert_eq!(detail.as_deref(), Some("adjunto recibido en el borrador"))
        }
        other => panic!("expected ack, got {other:?}"),
    }
    let composer = tab_composer(&shell, vcx, tab_id);
    let attachments = composer.read_with(vcx, |c, _| c.attachments().to_vec());
    assert_eq!(attachments.len(), 1);
    let first = attachments[0].clone();
    let expected_dir = store::paths::app_data_dir_path()
        .unwrap()
        .join("dronte")
        .join("attachments");
    assert!(first.starts_with(&expected_dir), "{}", first.display());
    assert_eq!(first.extension().and_then(|e| e.to_str()), Some("md"));
    let content = std::fs::read_to_string(&first).unwrap();
    assert!(content.contains("```sql\nSELECT id, nombre FROM clientes WHERE activo = 1\n```"));
    assert!(content.contains("| id | nombre |"));
    assert!(content.contains("| 2 | NULL |"));
    assert!(content.contains("Solo clientes activos"));
    assert!(content.contains("**Motor:** mysql"));
    assert!(content.contains("**Entorno:** local"));
    assert_eq!(
        composer
            .read_with(vcx, |c, _| c.dronte_chip_label(&first).map(str::to_string))
            .as_deref(),
        Some("Dronte · 2 filas")
    );
    // Nothing was sent: the tab is still a draft and no thread exists (the test process shares
    // one chat database, so the threads the "Crear tarea" tests make do not count).
    let is_draft = vcx.update(|_, cx| {
        let tab = shell
            .read(cx)
            .slot(tab_id)
            .and_then(|s| s.handle.downcast::<ui_chat::ChatTab>())
            .unwrap();
        tab.read(cx).thread_id().is_none()
            && shell
                .read(cx)
                .chat
                .read(cx)
                .hub()
                .unwrap()
                .read(cx)
                .threads()
                .iter()
                .all(|t| t.project_root.ends_with(super::eco_tasks::THREAD_PROJECT))
    });
    assert!(is_draft, "a Dronte attachment never sends the message");
    assert_eq!(
        composer.read_with(vcx, |c, cx| c.text(cx)),
        "",
        "the draft text stays empty"
    );

    // Production: the dialog asks first; Cancelar answers permission_denied and adds nothing.
    let mut production = attachment;
    production.environment = dl::Environment::Production;
    let rx = ask(
        &server,
        dl::Message::SendAttachment {
            target: target.clone(),
            attachment: production.clone(),
        },
    );
    wait_until(vcx, "the production dialog", |vcx| {
        vcx.update(|_, cx| shell.read(cx).dronte.pending_production.is_some())
    });
    assert!(
        testing::bounds_of(vcx, "dronte-add").is_some(),
        "Añadir is painted"
    );
    assert!(
        testing::bounds_of(vcx, "dronte-cancel").is_some(),
        "Cancelar is painted"
    );
    assert!(
        matches!(rx.try_recv(), Err(TryRecvError::Empty)),
        "nothing is answered before the user decides"
    );
    testing::click_id(vcx, "dronte-cancel");
    let env = reply(vcx, &rx, Duration::from_secs(10));
    match env.kind {
        dl::Message::Error { code, .. } => assert_eq!(code, dl::error_codes::PERMISSION_DENIED),
        other => panic!("expected permission_denied, got {other:?}"),
    }
    assert_eq!(
        composer.read_with(vcx, |c, _| c.attachments().len()),
        1,
        "cancelled production adds nothing"
    );

    // Production accepted: Añadir writes the file, adds the chip and answers ack.
    let rx = ask(
        &server,
        dl::Message::SendAttachment {
            target,
            attachment: production,
        },
    );
    wait_until(vcx, "the second production dialog", |vcx| {
        vcx.update(|_, cx| shell.read(cx).dronte.pending_production.is_some())
    });
    testing::click_id(vcx, "dronte-add");
    let env = reply(vcx, &rx, Duration::from_secs(10));
    assert!(
        matches!(env.kind, dl::Message::Ack { .. }),
        "expected ack, got {:?}",
        env.kind
    );
    let attachments = composer.read_with(vcx, |c, _| c.attachments().to_vec());
    assert_eq!(attachments.len(), 2);
    let second = attachments[1].clone();
    assert_ne!(second, first);
    let content = std::fs::read_to_string(&second).unwrap();
    assert!(content.contains("**Entorno:** producción"));
    assert_eq!(
        composer
            .read_with(vcx, |c, _| c.dronte_chip_label(&second).map(str::to_string))
            .as_deref(),
        Some("Dronte · 2 filas")
    );
    stop_link(&shell, vcx);
}

#[gpui::test]
fn new_chat_from_dronte_prepares_a_focused_draft_and_never_sends(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    load_hub(&shell, vcx);
    let tmp = tempfile::tempdir().unwrap();
    let project = mkdir(tmp.path(), "facturacion");
    add_project(&shell, vcx, &project);
    let server = start_link(&shell, vcx, unique_pipe("absent"), "newchat");

    let attachment = local_attachment();
    let env = reply(
        vcx,
        &ask(
            &server,
            dl::Message::NewChat {
                title: "Revisar pedidos".into(),
                project: Some("facturacion".into()),
                agent: Some("codex".into()),
                prompt: Some("Revisa esta consulta".into()),
                attachment: Some(attachment),
            },
        ),
        Duration::from_secs(10),
    );
    let chat_id = match env.kind {
        dl::Message::Ack {
            detail: Some(detail),
        } => detail,
        other => panic!("expected ack with the new chat id, got {other:?}"),
    };
    let tab_id = vcx
        .update(|_, cx| shell.read(cx).active_id())
        .expect("the new chat is in front");
    assert_eq!(chat_id, format!("tab-{}", tab_id.as_u64()));
    let tab = vcx
        .update(|_, cx| shell.read(cx).active_chat_tab(cx))
        .expect("active chat tab");
    assert_eq!(
        tab.read_with(vcx, |t, cx| t.title(cx).to_string()),
        "Revisar pedidos"
    );
    let view = tab.read_with(vcx, |t, _| t.view().clone());
    let (agent, project_of, text) = view.read_with(vcx, |v, cx| {
        let spec = v.draft_spec().expect("still a draft");
        (
            spec.agent.clone(),
            spec.project.clone(),
            v.composer().read(cx).text(cx),
        )
    });
    assert_eq!(agent, agents_driver::AgentKind::Codex);
    assert_eq!(project_of.as_deref(), Some(project.as_path()));
    assert_eq!(text, "Revisa esta consulta");
    let composer = tab_composer(&shell, vcx, tab_id);
    assert_eq!(composer.read_with(vcx, |c, _| c.attachments().len()), 1);
    // Nothing sent: the hub has no thread of this project and the tab is still a draft.
    let still_draft = vcx.update(|_, cx| {
        shell
            .read(cx)
            .chat
            .read(cx)
            .hub()
            .unwrap()
            .read(cx)
            .threads()
            .iter()
            .all(|t| !crate::paths::same_path(&t.project_root, &project))
    });
    assert!(still_draft, "new_chat never sends the prompt");

    // list_targets reports it with the id Dronte got, its title, project and agent.
    let env = reply(
        vcx,
        &ask(&server, dl::Message::ListTargets),
        Duration::from_secs(10),
    );
    match env.kind {
        dl::Message::Targets { targets } => {
            let target = targets
                .iter()
                .find(|t| t.id == chat_id)
                .expect("the new chat is listed");
            assert_eq!(target.title, "Revisar pedidos");
            assert_eq!(target.project, "facturacion");
            assert_eq!(target.agent, "codex");
            assert!(target.focused);
        }
        other => panic!("expected targets, got {other:?}"),
    }
    stop_link(&shell, vcx);
}

#[gpui::test]
fn focus_with_sql_offers_a_chip_in_the_focused_chat_draft(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    load_hub(&shell, vcx);
    let server = start_link(&shell, vcx, unique_pipe("absent"), "focus");
    let tab_id = open_draft(&shell, vcx, None);
    let env = reply(
        vcx,
        &ask(
            &server,
            dl::Message::Focus {
                context: Some(dl::FocusContext {
                    connection_label: Some("Local facturación".into()),
                    sql: Some("SELECT * FROM clientes".into()),
                }),
            },
        ),
        Duration::from_secs(10),
    );
    assert!(matches!(env.kind, dl::Message::Ack { .. }));
    let composer = tab_composer(&shell, vcx, tab_id);
    wait_until(vcx, "the SQL chip", |vcx| {
        composer.read_with(vcx, |c, _| c.attachments().len()) == 1
    });
    let path = composer.read_with(vcx, |c, _| c.attachments()[0].clone());
    assert_eq!(path.extension().and_then(|e| e.to_str()), Some("sql"));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "SELECT * FROM clientes\n"
    );
    assert_eq!(
        composer
            .read_with(vcx, |c, _| c.dronte_chip_label(&path).map(str::to_string))
            .as_deref(),
        Some("SQL de Dronte · Local facturación")
    );
    stop_link(&shell, vcx);
}

#[gpui::test]
fn query_finished_shows_the_notification_with_duration_rows_or_masked_error(
    cx: &mut TestAppContext,
) {
    let (shell, vcx) = rig_db(cx, None);
    let server = start_link(&shell, vcx, unique_pipe("absent"), "query");
    let ok_label = unique_pipe("ok");
    let env = reply(
        vcx,
        &ask(
            &server,
            dl::Message::QueryFinished {
                label: ok_label.clone(),
                duration_ms: 12_340,
                rows: Some(42),
                ok: true,
                error_masked: None,
            },
        ),
        Duration::from_secs(10),
    );
    assert!(matches!(env.kind, dl::Message::Ack { .. }));
    wait_until(vcx, "the query toast", |_| {
        crate::notify::last_toast().is_some_and(|(_, title, line1, _)| {
            title == format!("Consulta terminada en {ok_label}") && line1 == "12,3 s · 42 filas"
        })
    });
    let fail_label = unique_pipe("fail");
    let masked = "Duplicate entry '?' for key 'clientes.email'".to_string();
    let env = reply(
        vcx,
        &ask(
            &server,
            dl::Message::QueryFinished {
                label: fail_label.clone(),
                duration_ms: 11_000,
                rows: None,
                ok: false,
                error_masked: Some(masked.clone()),
            },
        ),
        Duration::from_secs(10),
    );
    assert!(matches!(env.kind, dl::Message::Ack { .. }));
    wait_until(vcx, "the failed query toast", |_| {
        crate::notify::last_toast().is_some_and(|(_, title, line1, line2)| {
            title == format!("Consulta fallida en {fail_label}")
                && line1 == "11,0 s"
                && line2 == masked
        })
    });
    stop_link(&shell, vcx);
}

#[gpui::test]
fn attachment_to_a_background_chat_pulses_its_tab_and_unknown_target_is_rejected(
    cx: &mut TestAppContext,
) {
    let (shell, vcx) = rig_db(cx, None);
    load_hub(&shell, vcx);
    let server = start_link(&shell, vcx, unique_pipe("absent"), "pulse");
    let first = open_draft(&shell, vcx, None);
    let second = open_draft(&shell, vcx, None);
    assert_eq!(
        vcx.update(|_, cx| shell.read(cx).active_id()),
        Some(second),
        "the second chat is in front"
    );
    let target = format!("tab-{}", first.as_u64());
    let env = reply(
        vcx,
        &ask(
            &server,
            dl::Message::SendAttachment {
                target,
                attachment: local_attachment(),
            },
        ),
        Duration::from_secs(10),
    );
    assert!(
        matches!(env.kind, dl::Message::Ack { .. }),
        "expected ack, got {:?}",
        env.kind
    );
    let composer = tab_composer(&shell, vcx, first);
    assert_eq!(composer.read_with(vcx, |c, _| c.attachments().len()), 1);
    let noticed = vcx.update(|_, cx| {
        let shell = shell.read(cx);
        (
            shell.dronte.tab_notice.contains(&first),
            shell.dronte.tab_pulse.contains_key(&first),
        )
    });
    assert_eq!(noticed, (true, true), "the background tab pulses once");

    // Opening the tab clears its notice and its one-shot pulse.
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| s.select_tab(first, window, cx));
    });
    vcx.run_until_parked();
    assert!(!vcx.update(|_, cx| {
        let shell = shell.read(cx);
        shell.dronte.tab_notice.contains(&first) || shell.dronte.tab_pulse.contains_key(&first)
    }));

    // An unknown chat answers `error unknown_target`.
    let env = reply(
        vcx,
        &ask(
            &server,
            dl::Message::SendAttachment {
                target: "chat-999".into(),
                attachment: local_attachment(),
            },
        ),
        Duration::from_secs(10),
    );
    match env.kind {
        dl::Message::Error { code, .. } => assert_eq!(code, dl::error_codes::UNKNOWN_TARGET),
        other => panic!("expected unknown_target, got {other:?}"),
    }
    stop_link(&shell, vcx);
}

#[gpui::test]
fn without_dronte_the_link_stays_idle(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let server = unique_pipe("idle-srv");
    let config = dl::LinkConfig::with_pipes(server, unique_pipe("idle-absent"));
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.dronte_bridge_mut().set_config(config);
            s.apply_dronte_link(cx);
        })
    });
    // Let the initial "absent" presence event arrive, then advance the clock ten minutes:
    // no timer fires, no request reaches the UI and the link never pretends Dronte is there.
    let settle_until = Instant::now() + Duration::from_millis(150);
    while Instant::now() < settle_until {
        vcx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    vcx.executor().advance_clock(Duration::from_secs(600));
    vcx.run_until_parked();
    let (running, present, jobs, flag) = vcx.update(|_, cx| {
        let shell = shell.read(cx);
        (
            shell.dronte.service().is_some(),
            shell.dronte.present(),
            shell.dronte.jobs_seen,
            cx.try_global::<ui_chat::DrontePresence>()
                .is_some_and(|p| p.present()),
        )
    });
    assert!(
        running,
        "the server pipe is open (blocked in ConnectNamedPipe)"
    );
    assert!(!present && !flag, "Dronte is absent");
    assert_eq!(jobs, 0, "no job reached the UI while Dronte is absent");
    stop_link(&shell, vcx);
}

#[gpui::test]
fn dronte_setting_opens_and_closes_the_link_pipe(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let server = unique_pipe("toggle");
    let config = dl::LinkConfig::with_pipes(server.clone(), unique_pipe("toggle-absent"));
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.dronte_bridge_mut().set_config(config);
            assert!(
                s.dronte.service().is_none(),
                "build alone does not open the pipe (finish_startup does)"
            );
            assert!(
                s.config.dronte.enabled,
                "«Conexión con Dronte» is on by default"
            );
            s.apply_dronte_link(cx);
        })
    });
    assert!(
        dl::pipe::connect(&server).is_ok(),
        "the setting on opens the server pipe"
    );
    // Off through the same path the settings screen uses (`ConfigChanged` -> `adopt_config`).
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            let mut next = (*s.config).clone();
            next.dronte.enabled = false;
            s.adopt_config(Arc::new(next), cx);
        })
    });
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| shell.read(cx).dronte.service().is_none()));
    // Gone, not only busy: the connection made above may still be closing.
    wait_until(vcx, "off closes the pipe: no pipe is left open", |_| {
        dl::pipe::connect(&server).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    });
    // On again: a fresh pipe with the same name.
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            let mut next = (*s.config).clone();
            next.dronte.enabled = true;
            s.adopt_config(Arc::new(next), cx);
        })
    });
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| shell.read(cx).dronte.service().is_some()));
    assert!(dl::pipe::connect(&server).is_ok(), "on reopens the pipe");
    stop_link(&shell, vcx);
}

#[test]
fn palette_offers_go_to_dronte() {
    let actions = crate::palette::base_actions();
    let entry = actions
        .iter()
        .find(|e| e.id == crate::palette::id::DRONTE_FOCUS)
        .expect("«Ir a Dronte» is in the palette");
    assert_eq!(entry.title.as_ref(), "Ir a Dronte");
}
