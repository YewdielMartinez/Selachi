//! M3 (Dronte `@` mentions) and M4 (mini table + live SQL dot) window tests with a fake Dronte
//! server on unique named pipes. No real Dronte, no user pipes.

use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use dronte_link as dl;
use dronte_link::pipe::serve;

pub(super) fn unique_pipe(tag: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        r"\\.\pipe\dronte-ui-test-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}

#[derive(Default)]
pub(super) struct FakeDronte {
    requests: Mutex<Vec<String>>,
}

impl FakeDronte {
    pub(super) fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
    pub(super) fn count(&self, starts: &str) -> usize {
        self.requests()
            .iter()
            .filter(|r| r.starts_with(starts))
            .count()
    }
}

pub(super) fn spawn_fake_dronte(tag: &str) -> (Arc<dl::LinkService>, Arc<FakeDronte>) {
    let dronte_pipe = unique_pipe(&format!("{tag}-server"));
    let seen = Arc::new(FakeDronte::default());
    let log = Arc::clone(&seen);
    let server = serve(&dronte_pipe, move |conn| {
        while let Some(envelope) = conn.receive()? {
            let dl::Envelope { id, kind, .. } = envelope;
            let reply = match kind {
                dl::Message::Hello { .. } => dl::Message::HelloAck {
                    app: "dronte".into(),
                    version: "1.1.0".into(),
                    pid: 42,
                },
                dl::Message::MentionComplete { prefix } => {
                    log.requests
                        .lock()
                        .unwrap()
                        .push(format!("complete:{prefix}"));
                    let mut candidates = Vec::new();
                    if "clientes".starts_with(&prefix) || prefix.is_empty() {
                        candidates.push(dl::MentionCandidate {
                            mention: dl::Mention::Table {
                                name: "clientes".into(),
                            },
                            kind: "table".into(),
                            label: "clientes".into(),
                            detail: Some("local · Local facturación · facturacion".into()),
                        });
                        candidates.push(dl::MentionCandidate {
                            mention: dl::Mention::Column {
                                table: "clientes".into(),
                                column: "nombre".into(),
                            },
                            kind: "column".into(),
                            label: "clientes.nombre".into(),
                            detail: Some("local · facturacion".into()),
                        });
                    }
                    if "resultado".starts_with(&prefix) || prefix.is_empty() {
                        candidates.push(dl::MentionCandidate {
                            mention: dl::Mention::Result,
                            kind: "result".into(),
                            label: "resultado".into(),
                            detail: Some("local · facturacion".into()),
                        });
                    }
                    if "historial".starts_with(&prefix) || prefix.is_empty() {
                        candidates.push(dl::MentionCandidate {
                            mention: dl::Mention::History,
                            kind: "history".into(),
                            label: "historial".into(),
                            detail: Some("local · facturacion".into()),
                        });
                    }
                    if "query:denegada".starts_with(&prefix) {
                        candidates.push(dl::MentionCandidate {
                            mention: dl::Mention::Query {
                                name: "denegada".into(),
                            },
                            kind: "query".into(),
                            label: "query:denegada".into(),
                            detail: Some("local · facturacion".into()),
                        });
                    }
                    dl::Message::MentionCandidates { candidates }
                }
                dl::Message::MentionQuery { mention } => {
                    log.requests
                        .lock()
                        .unwrap()
                        .push(format!("query:{mention:?}"));
                    let card = match mention.clone() {
                        dl::Mention::Result => dl::MentionCard {
                            mention,
                            title: "Último resultado".into(),
                            subtitle: Some("local · facturacion".into()),
                            detail: Some(
                                "3 filas · 2 columnas. Las filas requieren permiso.".into(),
                            ),
                            status: Some(dl::mention_status::ROWS_REQUIRE_PERMISSION.into()),
                            columns: vec!["id".into(), "nombre".into()],
                            rows: Vec::new(),
                            svg: None,
                        },
                        dl::Mention::Column { table, column } => dl::MentionCard {
                            mention,
                            title: format!("{table}.{column}"),
                            subtitle: Some("local · facturacion".into()),
                            detail: Some("VARCHAR(120), admite NULL".into()),
                            status: None,
                            columns: Vec::new(),
                            rows: Vec::new(),
                            svg: None,
                        },
                        dl::Mention::Query { name } if name == "denegada" => dl::MentionCard {
                            mention,
                            title: "Consulta denegada".into(),
                            subtitle: None,
                            detail: Some("Las menciones están desactivadas en Dronte.".into()),
                            status: Some(dl::mention_status::DENIED.into()),
                            columns: Vec::new(),
                            rows: Vec::new(),
                            svg: None,
                        },
                        _ => dl::MentionCard {
                            mention,
                            title: "clientes".into(),
                            subtitle: Some("local · facturacion".into()),
                            detail: Some("id INT, nombre VARCHAR(120)".into()),
                            status: None,
                            columns: vec!["id".into(), "nombre".into()],
                            rows: Vec::new(),
                            svg: None,
                        },
                    };
                    dl::Message::MentionCards { cards: vec![card] }
                }
                dl::Message::MentionRows { mention, .. } => {
                    log.requests.lock().unwrap().push("rows".into());
                    dl::Message::MentionCards {
                        cards: vec![dl::MentionCard {
                            mention,
                            title: "Último resultado".into(),
                            subtitle: Some("local · facturacion".into()),
                            detail: Some("3 filas".into()),
                            status: None,
                            columns: vec!["id".into(), "nombre".into()],
                            rows: vec![
                                vec![Some("1".into()), Some("Ana".into())],
                                vec![Some("2".into()), None],
                            ],
                            svg: None,
                        }],
                    }
                }
                dl::Message::ValidateSql { sql, .. } => {
                    log.requests.lock().unwrap().push(format!("validate:{sql}"));
                    let status = if sql.contains("warn") {
                        dl::SqlStatus::Warning
                    } else if sql.contains("bad") {
                        dl::SqlStatus::Error
                    } else if sql.contains("???") {
                        dl::SqlStatus::Unknown
                    } else {
                        dl::SqlStatus::Ok
                    };
                    let issues = if status == dl::SqlStatus::Warning {
                        vec![dl::SqlIssue {
                            message: "columna desconocida".into(),
                            suggestion: Some("nombre".into()),
                        }]
                    } else {
                        Vec::new()
                    };
                    dl::Message::SqlValidation { status, issues }
                }
                _ => dl::Message::Error {
                    code: dl::error_codes::INVALID_MESSAGE.into(),
                    message: "unexpected".into(),
                },
            };
            conn.send(&dl::Envelope::new(id, reply))?;
        }
        Ok(())
    })
    .expect("fake dronte server starts");
    // The fake server lives for the whole test process (tests only).
    std::mem::forget(server);
    let service = Arc::new(
        dl::LinkService::start(dl::LinkConfig::with_pipes(
            unique_pipe(&format!("{tag}-selachi")),
            dronte_pipe,
        ))
        .expect("selachi test pipe"),
    );
    (service, seen)
}

pub(super) fn advance_ms(vcx: &mut VisualTestContext, ms: u64) {
    vcx.executor().advance_clock(Duration::from_millis(ms));
    vcx.run_until_parked();
}

pub(super) fn install_dronte(
    cx: &mut VisualTestContext,
    service: Arc<dl::LinkService>,
    present: bool,
) {
    cx.update(|_, cx| {
        cx.set_global(crate::dronte::DrontePresence::new());
        cx.set_global(crate::dronte::DronteClient::from_service(Some(service)));
    });
    if present {
        cx.update(|_, cx| {
            cx.try_global::<crate::dronte::DrontePresence>()
                .unwrap()
                .set(true);
        });
    }
}

pub(super) fn dronte_sample_markdown(rows: usize, cols: usize) -> String {
    let mut out = String::from(
        "# Resultado de Dronte\n\n- **Motor:** mysql\n- **Entorno:** local\n- **Filas:** ",
    );
    out.push_str(&rows.to_string());
    out.push_str("\n\n## Consulta\n\n```sql\nSELECT * FROM clientes\n```\n\n## Resultado\n\n|");
    for c in 0..cols {
        out.push_str(&format!(" col{c} |"));
    }
    out.push_str("\n|");
    for _ in 0..cols {
        out.push_str(" --- |");
    }
    out.push('\n');
    for r in 0..rows {
        out.push('|');
        for c in 0..cols {
            if c == 0 {
                out.push_str(&format!(" {} |", 10 * (rows - r)));
            } else if c == 1 && r == 0 {
                out.push_str(" NULL |");
            } else {
                out.push_str(&format!(" r{r}c{c} |"));
            }
        }
        out.push('\n');
    }
    out
}

/// Serializes the two window tests that read the global parse/sort counters.
pub(super) static TABLE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
