//! Window tests of the Selachi -> Dronte direction with a fake Dronte server on a unique test
//! pipe: `project_opened` once per change (link note, sidebar note and production strip on the
//! linked project), `open_in_dronte` with the linked connection and `focus` («Ir a Dronte»).

use super::dronte::{
    ask, open_draft, reply, start_link, stop_link, tab_composer, unique_pipe, wait_for_chat,
    wait_until,
};
use super::projects::{add_project, mkdir, rig_db};
use super::*;

use std::sync::Mutex;
use std::time::Duration;

use dronte_link as dl;

#[derive(Default)]
struct PeerLog {
    project_opened: Vec<(String, String)>,
    open_in_dronte: Vec<(String, Option<String>)>,
    focus: usize,
}

fn fake_dronte(pipe: &str) -> (dl::pipe::ServerHandle, Arc<Mutex<PeerLog>>) {
    let log: Arc<Mutex<PeerLog>> = Arc::default();
    let sink = Arc::clone(&log);
    let server = dl::pipe::serve(pipe, move |conn| {
        while let Some(envelope) = conn.receive()? {
            let dl::Envelope { id, kind, .. } = envelope;
            match kind {
                dl::Message::Hello { .. } => conn.send(&dl::Envelope::new(
                    id,
                    dl::Message::HelloAck {
                        app: "dronte".into(),
                        version: "1.1.0".into(),
                        pid: 4242,
                    },
                ))?,
                dl::Message::ProjectOpened { name, path } => {
                    sink.lock().unwrap().project_opened.push((name, path));
                    conn.send(&dl::Envelope::new(
                        id,
                        dl::Message::ProjectLink {
                            connection_label: Some("Producción".into()),
                            environment: dl::ContextEnvironment::Production,
                            env_file_detected: true,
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
                dl::Message::Focus { .. } => {
                    sink.lock().unwrap().focus += 1;
                    conn.send(&dl::Envelope::new(id, dl::Message::Ack { detail: None }))?;
                }
                _ => conn.send_error(&id, "invalid_message", "unexpected")?,
            }
        }
        Ok(())
    })
    .expect("fake Dronte server starts");
    (server, log)
}

#[gpui::test]
fn project_link_open_in_dronte_and_focus_talk_to_dronte(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    {
        let _guard = super::CHAT_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.chat.update(cx, |c, cx| c.ensure(cx))));
        wait_for_chat(&shell, vcx);
    }
    let dronte_pipe = unique_pipe("dronte-peer");
    let (peer, log) = fake_dronte(&dronte_pipe);
    let server = start_link(&shell, vcx, dronte_pipe, "peer-srv");

    // V1: selecting a project sends project_opened once and stores Dronte's link.
    let tmp = tempfile::tempdir().unwrap();
    let project = mkdir(tmp.path(), "facturacion");
    add_project(&shell, vcx, &project);
    wait_until(vcx, "the project link", |vcx| {
        vcx.update(|_, cx| shell.read(cx).dronte.links.contains_key(&project))
    });
    let notes = vcx.update(|_, cx| {
        shell
            .read(cx)
            .dronte_project_notes()
            .get(&project)
            .map(|n| n.to_string())
    });
    assert_eq!(notes.as_deref(), Some("Base de datos: Producción (Dronte)"));
    // The same project again is not repeated.
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.dronte_project_changed(cx)));
    vcx.run_until_parked();
    assert_eq!(
        log.lock().unwrap().project_opened,
        vec![("facturacion".to_string(), project.display().to_string())]
    );

    // V2: SQL from a chat of the linked project goes with the linked connection name.
    let tab_id = open_draft(&shell, vcx, Some(project.clone()));
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.dronte_open_in_dronte(
                "SELECT count(*) FROM pedidos".into(),
                Some(project.clone()),
                cx,
            )
        })
    });
    wait_until(vcx, "open_in_dronte at Dronte", |vcx| {
        vcx.run_until_parked();
        log.lock().unwrap().open_in_dronte.len() == 1
    });
    assert_eq!(
        log.lock().unwrap().open_in_dronte[0],
        (
            "SELECT count(*) FROM pedidos".to_string(),
            Some("Producción".to_string())
        )
    );

    // Palette «Ir a Dronte» handler: `focus` to Dronte.
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.dronte_focus_app(cx)));
    wait_until(vcx, "focus at Dronte", |vcx| {
        vcx.run_until_parked();
        log.lock().unwrap().focus == 1
    });

    // V3: production context paints the strip on the linked project's chat; local removes it.
    let composer = tab_composer(&shell, vcx, tab_id);
    let env = reply(
        vcx,
        &ask(
            &server,
            dl::Message::ContextChanged {
                connection_label: "Producción".into(),
                engine: "postgresql".into(),
                environment: dl::ContextEnvironment::Production,
                database: None,
            },
        ),
        Duration::from_secs(10),
    );
    assert!(matches!(env.kind, dl::Message::Ack { .. }));
    assert_eq!(
        composer
            .read_with(vcx, |c, _| c.dronte_production().map(str::to_string))
            .as_deref(),
        Some("Dronte: producción · Producción")
    );
    let env = reply(
        vcx,
        &ask(
            &server,
            dl::Message::ContextChanged {
                connection_label: "Local".into(),
                engine: "postgresql".into(),
                environment: dl::ContextEnvironment::Local,
                database: None,
            },
        ),
        Duration::from_secs(10),
    );
    assert!(matches!(env.kind, dl::Message::Ack { .. }));
    assert_eq!(
        composer.read_with(vcx, |c, _| c.dronte_production().map(str::to_string)),
        None
    );
    stop_link(&shell, vcx);
    peer.stop();
}
