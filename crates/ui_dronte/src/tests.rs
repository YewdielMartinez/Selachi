//! Tests of the «Base de datos» panel: pure tree/filter model, empty state with «Abrir Dronte»,
//! click card + double-click/SQL open + drag payload, virtualization of 5000 tables, and a fake
//! Dronte server on a real test pipe (`schema_tree`, `check_entity`, `mention_query` with `svg`).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dronte_link::{
    ContextEnvironment, LinkError, Mention, MentionCard, SchemaConnection, SchemaDatabase,
    SchemaTable,
};
use gpui::{Entity, TestAppContext, VisualTestContext};
use panel_api::{PanelCtx, PanelZone, WidthClass};
use theme::Theme;
use ui_kit::testing;

use crate::client::DronteBackend;
use crate::model::{TableRef, TreeRow, initial_expanded, rows, table_mention};
use crate::view::{DrontePanel, LoadState};

fn table(name: &str, kind: &str) -> SchemaTable {
    SchemaTable {
        name: name.into(),
        kind: kind.into(),
    }
}

fn schema() -> Vec<SchemaConnection> {
    vec![
        SchemaConnection {
            label: "Demo".into(),
            engine: "sqlite".into(),
            environment: ContextEnvironment::Local,
            databases: vec![SchemaDatabase {
                name: "demo".into(),
                tables: vec![table("notas", "table")],
            }],
        },
        SchemaConnection {
            label: "Local facturación".into(),
            engine: "mysql".into(),
            environment: ContextEnvironment::Local,
            databases: vec![SchemaDatabase {
                name: "facturacion".into(),
                tables: vec![table("clientes", "table"), table("facturas", "table")],
            }],
        },
    ]
}

struct FakeBackend {
    present: AtomicBool,
    linked: Mutex<Option<String>>,
    schema: Vec<SchemaConnection>,
    absent: bool,
    cards: Mutex<Vec<MentionCard>>,
    opened: Mutex<Vec<(String, Option<String>)>>,
    exe: Mutex<Option<PathBuf>>,
    launched: AtomicUsize,
    schema_calls: AtomicUsize,
}

impl FakeBackend {
    fn with_schema(schema: Vec<SchemaConnection>, linked: Option<&str>) -> Self {
        Self {
            present: AtomicBool::new(true),
            linked: Mutex::new(linked.map(str::to_string)),
            schema,
            absent: false,
            cards: Mutex::new(Vec::new()),
            opened: Mutex::new(Vec::new()),
            exe: Mutex::new(None),
            launched: AtomicUsize::new(0),
            schema_calls: AtomicUsize::new(0),
        }
    }

    fn absent() -> Self {
        let mut fake = Self::with_schema(Vec::new(), None);
        fake.absent = true;
        fake.present.store(false, Ordering::SeqCst);
        fake
    }
}

impl DronteBackend for FakeBackend {
    fn present(&self) -> bool {
        self.present.load(Ordering::SeqCst)
    }

    fn linked_connection(&self) -> Option<String> {
        self.linked.lock().unwrap().clone()
    }

    fn schema_tree(&self, _connection: Option<String>) -> Result<Vec<SchemaConnection>, LinkError> {
        self.schema_calls.fetch_add(1, Ordering::SeqCst);
        if self.absent {
            Err(LinkError::DronteAbsent)
        } else {
            Ok(self.schema.clone())
        }
    }

    fn mention_cards(&self, mention: Mention) -> Result<Vec<MentionCard>, LinkError> {
        Ok(self
            .cards
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.mention == mention)
            .cloned()
            .collect())
    }

    fn open_in_dronte(&self, sql: &str, connection: Option<String>) -> Result<(), LinkError> {
        self.opened
            .lock()
            .unwrap()
            .push((sql.to_string(), connection));
        Ok(())
    }

    fn exe_path(&self) -> Option<PathBuf> {
        self.exe.lock().unwrap().clone()
    }

    fn launch(&self) -> Result<(), String> {
        self.launched.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn ctx() -> PanelCtx {
    PanelCtx::new(PanelZone::Right, WidthClass::Regular, Theme::dark())
}

fn settle(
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

fn open(
    cx: &mut TestAppContext,
    backend: Arc<FakeBackend>,
) -> (Entity<DrontePanel>, &mut VisualTestContext) {
    let c = ctx();
    let b: Arc<dyn DronteBackend> = backend;
    testing::open_window(cx, move |_, cx| DrontePanel::new(c, b, cx))
}

#[test]
fn linked_connection_is_first_and_expanded_and_filter_is_instant() {
    let connections = schema();
    let expanded = initial_expanded(&connections, Some("Local facturación"));
    let tree = rows(&connections, Some("Local facturación"), &expanded, "");
    assert!(matches!(
        &tree[0],
        TreeRow::Connection { label, linked: true, expanded: true, .. }
            if label == "Local facturación"
    ));
    assert!(
        matches!(&tree[1], TreeRow::Database { name, expanded: true, .. } if name == "facturacion")
    );
    assert!(matches!(&tree[2], TreeRow::Table { table } if table.table == "clientes"));
    assert!(matches!(&tree[3], TreeRow::Table { table } if table.table == "facturas"));
    assert!(matches!(
        &tree[4],
        TreeRow::Connection { label, linked: false, expanded: false, .. } if label == "Demo"
    ));

    // Filter matches table/view names case-insensitively and keeps their headers.
    let filtered = rows(&connections, Some("Local facturación"), &expanded, "CLI");
    assert_eq!(filtered.len(), 3);
    assert!(matches!(&filtered[2], TreeRow::Table { table } if table.table == "clientes"));
    assert!(rows(&connections, None, &HashSet::new(), "zzz").is_empty());

    // 5000 tables: flattening and filtering stay fast and complete.
    let big = vec![SchemaConnection {
        label: "Grande".into(),
        engine: "postgresql".into(),
        environment: ContextEnvironment::Local,
        databases: vec![SchemaDatabase {
            name: "bd".into(),
            tables: (0..5000)
                .map(|i| {
                    table(
                        &format!("tabla_{i}"),
                        if i % 7 == 0 { "view" } else { "table" },
                    )
                })
                .collect(),
        }],
    }];
    let expanded = initial_expanded(&big, Some("Grande"));
    let start = Instant::now();
    let all = rows(&big, Some("Grande"), &expanded, "");
    assert_eq!(all.len(), 5002, "connection + database + 5000 tables");
    let only = rows(&big, Some("Grande"), &expanded, "tabla_4999");
    assert_eq!(only.len(), 3);
    assert!(matches!(&only[2], TreeRow::Table { table } if table.table == "tabla_4999"));
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(
        table_mention("clientes"),
        Mention::Table {
            name: "clientes".into()
        }
    );
}

#[gpui::test]
fn empty_state_without_dronte_offers_opening_the_exe(cx: &mut TestAppContext) {
    let backend = Arc::new(FakeBackend::absent());
    *backend.exe.lock().unwrap() = Some(PathBuf::from(r"C:\falso\dronte.exe"));
    let (panel, vcx) = open(cx, backend.clone());
    settle(vcx, "absent state", |vcx| {
        panel.read_with(vcx, |p, _| matches!(p.state, LoadState::Absent))
    });
    assert!(testing::bounds_of(vcx, "dronte-empty").is_some());
    assert!(testing::bounds_of(vcx, "dronte-open-app").is_some());
    testing::click_id(vcx, "dronte-open-app");
    assert_eq!(
        backend.launched.load(Ordering::SeqCst),
        1,
        "the button tries to open dronte.exe through the fake backend"
    );
}

#[gpui::test]
fn schema_is_requested_on_open_and_on_refresh_never_in_a_loop(cx: &mut TestAppContext) {
    let backend = Arc::new(FakeBackend::with_schema(
        schema(),
        Some("Local facturación"),
    ));
    let (panel, vcx) = open(cx, backend.clone());
    settle(vcx, "schema loaded", |vcx| {
        panel.read_with(vcx, |p, _| matches!(p.state, LoadState::Ready(_)))
    });
    assert_eq!(backend.schema_calls.load(Ordering::SeqCst), 1);
    // Idle: nothing else asks Dronte (no timers, no polling).
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(10));
        vcx.run_until_parked();
    }
    assert_eq!(backend.schema_calls.load(Ordering::SeqCst), 1);
    assert!(backend.opened.lock().unwrap().is_empty());
    // Only «Refrescar» sends one more request.
    testing::click_id(vcx, "dronte-refresh");
    settle(vcx, "refreshed", |vcx| {
        vcx.run_until_parked();
        backend.schema_calls.load(Ordering::SeqCst) == 2
    });
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(10));
        vcx.run_until_parked();
    }
    assert_eq!(backend.schema_calls.load(Ordering::SeqCst), 2);
}

#[gpui::test]
fn click_shows_the_mention_card_double_click_opens_and_drag_carries_the_table(
    cx: &mut TestAppContext,
) {
    let backend = Arc::new(FakeBackend::with_schema(
        schema(),
        Some("Local facturación"),
    ));
    backend.cards.lock().unwrap().push(MentionCard {
        mention: Mention::Table {
            name: "clientes".into(),
        },
        title: "clientes".into(),
        subtitle: Some("local · Local facturación · facturacion".into()),
        detail: Some("Tabla · 4 columnas".into()),
        status: None,
        columns: Vec::new(),
        rows: Vec::new(),
        svg: None,
    });
    let (panel, vcx) = open(cx, backend.clone());
    settle(vcx, "schema loaded", |vcx| {
        panel.read_with(vcx, |p, _| matches!(p.state, LoadState::Ready(_)))
    });
    let first = panel.read_with(vcx, |p, _| p.tree_rows()[0].clone());
    assert!(
        matches!(first, TreeRow::Connection { label, linked: true, expanded: true, .. } if label == "Local facturación")
    );
    assert_eq!(panel.read_with(vcx, |p, _| p.tree_rows().len()), 5);

    // Click on the `clientes` row (index 2: connection, database, clientes...) asks for its card.
    testing::click_id(vcx, "dronte-row-2");
    settle(vcx, "card ready", |vcx| {
        panel.read_with(
            vcx,
            |p, _| matches!(&p.card, crate::view::CardState::Ready(t, _) if t.table == "clientes"),
        )
    });
    assert!(testing::bounds_of(vcx, "dronte-card").is_some());
    assert_eq!(
        panel.read_with(vcx, |p, _| p.selected_table().map(|t| t.table.clone())),
        Some("clientes".to_string())
    );

    // Double click on `facturas` opens it in Dronte with SELECT * FROM and the connection alias.
    let facturas = TableRef {
        connection: "Local facturación".into(),
        database: "facturacion".into(),
        table: "facturas".into(),
        kind: "table".into(),
    };
    panel.update(vcx, |p, cx| p.open_table(&facturas, cx));
    settle(vcx, "open_in_dronte", |vcx| {
        vcx.run_until_parked();
        !backend.opened.lock().unwrap().is_empty()
    });
    assert_eq!(
        backend.opened.lock().unwrap().as_slice(),
        [(
            "SELECT * FROM facturas".to_string(),
            Some("Local facturación".to_string())
        )]
    );

    // Dragging a table carries the `@tabla` payload the composer accepts.
    let payload = panel.read_with(vcx, |p, _| p.drag_payload("clientes"));
    assert_eq!(
        payload,
        ui_chat::DraggedTable {
            name: "clientes".into()
        }
    );
}

#[gpui::test]
fn five_thousand_tables_render_virtualized_and_filter_locally(cx: &mut TestAppContext) {
    let big = vec![SchemaConnection {
        label: "Grande".into(),
        engine: "postgresql".into(),
        environment: ContextEnvironment::Local,
        databases: vec![SchemaDatabase {
            name: "bd".into(),
            tables: (0..5000)
                .map(|i| table(&format!("tabla_{i}"), "table"))
                .collect(),
        }],
    }];
    let backend = Arc::new(FakeBackend::with_schema(big, Some("Grande")));
    let (panel, vcx) = open(cx, backend);
    settle(vcx, "5000 tables loaded", |vcx| {
        panel.read_with(vcx, |p, _| matches!(p.state, LoadState::Ready(_)))
    });
    assert_eq!(panel.read_with(vcx, |p, _| p.tree_rows().len()), 5002);
    // The virtualized list paints only the visible window; the first row is on screen.
    assert!(testing::bounds_of(vcx, "dronte-row-0").is_some());
    assert!(testing::bounds_of(vcx, "dronte-row-4999").is_none());
    // Typing in the filter narrows locally and immediately (no Dronte request involved).
    panel.update(vcx, |p, cx| p.set_query("tabla_4999", cx));
    vcx.run_until_parked();
    assert_eq!(panel.read_with(vcx, |p, _| p.tree_rows().len()), 3);
}

#[cfg(windows)]
#[test]
fn fake_dronte_server_on_a_real_pipe_answers_schema_entity_and_diagram_svg() {
    use dronte_link::pipe::serve;
    use dronte_link::{Envelope, LinkConfig, LinkService, MentionCard, Message};
    use std::sync::atomic::AtomicU32;

    static NEXT: AtomicU32 = AtomicU32::new(0);
    let unique = |tag: &str| {
        format!(
            r"\\.\pipe\ui-dronte-test-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        )
    };
    let dronte_pipe = unique("dronte");
    let server = serve(&dronte_pipe, move |conn| {
        let mut hello = false;
        while let Some(Envelope { id, kind, .. }) = conn.receive()? {
            match kind {
                Message::Hello { .. } => {
                    hello = true;
                    conn.send(&Envelope::new(
                        id,
                        Message::HelloAck {
                            app: "dronte".into(),
                            version: "1.2.0".into(),
                            pid: 7,
                        },
                    ))?;
                }
                Message::SchemaTree { .. } if hello => {
                    conn.send(&Envelope::new(
                        id,
                        Message::Schema {
                            connections: schema(),
                        },
                    ))?;
                }
                Message::MentionQuery { mention } if hello => {
                    conn.send(&Envelope::new(
                        id,
                        Message::MentionCards {
                            cards: vec![MentionCard {
                                mention,
                                title: "Diagrama de clientes".into(),
                                subtitle: Some("local · Local facturación".into()),
                                detail: None,
                                status: None,
                                columns: Vec::new(),
                                rows: Vec::new(),
                                svg: Some("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"60\" height=\"30\"><rect width=\"60\" height=\"30\" fill=\"#222\"/></svg>".into()),
                            }],
                        },
                    ))?;
                }
                Message::CheckEntity { .. } if hello => {
                    conn.send(&Envelope::new(
                        id,
                        Message::EntityReport {
                            table: "clientes".into(),
                            issues: vec![dronte_link::EntityIssue {
                                field: "email".into(),
                                kind: "missing_in_code".into(),
                                detail: "VARCHAR(120) no está en la entidad".into(),
                            }],
                        },
                    ))?;
                }
                _ => conn.send_error(&id, dronte_link::error_codes::INVALID_MESSAGE, "unexpected")?,
            }
        }
        Ok(())
    })
    .expect("fake Dronte server starts");

    let service = Arc::new(
        LinkService::start(LinkConfig::with_pipes(unique("selachi"), dronte_pipe)).unwrap(),
    );
    let shared = crate::DronteShared::default();
    shared.set_service(Some(service.clone()));
    shared.set_present(true);
    let client = shared.client();

    let connections = client.schema_tree(None).expect("schema tree");
    assert_eq!(connections.len(), 2);
    assert_eq!(connections[1].databases[0].tables[0].name, "clientes");

    let cards = client
        .mention_cards(Mention::Diagram {
            table: "clientes".into(),
            hops: 1,
        })
        .expect("mention cards");
    let svg = cards[0].svg.as_deref().expect("svg in card");
    assert!(svg.starts_with("<svg") && svg.contains("</svg>"));

    let report = service
        .check_entity(
            "struct Cliente {}",
            "rust",
            None,
            Some("Local facturación".into()),
        )
        .expect("entity report");
    assert_eq!(report.table, "clientes");
    assert_eq!(report.issues[0].kind, "missing_in_code");

    service.stop();
    server.stop();
}
