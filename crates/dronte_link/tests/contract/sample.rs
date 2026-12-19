//! Shared samples of the bridge contract: every JSON example of `docs/puente.md` (revision 1.1,
//! which already carries the fields of revision 1.2) and envelopes of the revision 1.2 types.

use dronte_link::{
    Attachment, ContextEnvironment, EntityIssue, Envelope, Environment, Mention, MentionCard,
    Message, SchemaConnection, SchemaDatabase, SchemaTable, SqlIssue, SqlStatus,
};

pub const DOC_EXAMPLES: &[&str] = &[
    r#"{"v":1,"id":"1","type":"hello","app":"dronte","version":"1.1.0","pid":4242}"#,
    r#"{"v":1,"id":"1","type":"hello_ack","app":"selachi","version":"1.1.0","pid":1717}"#,
    r#"{"v":1,"id":"3","type":"ping"}"#,
    r#"{"v":1,"id":"3","type":"pong"}"#,
    r#"{"v":1,"id":"5","type":"list_targets"}"#,
    r#"{"v":1,"id":"5","type":"targets","targets":[{"id":"chat-1","title":"Revisar pedidos","project":"facturacion","agent":"opencode","focused":true}]}"#,
    r#"{"v":1,"id":"7","type":"send_attachment","target":"chat-1","attachment":{"query":"SELECT id, nombre FROM clientes WHERE activo = 1","engine":"mysql","columns":["id","nombre"],"rows":[["1","Ana"],["2",null]],"note":"Solo clientes activos","environment":"local"}}"#,
    r#"{"v":1,"id":"7","type":"ack","detail":"adjunto recibido en el borrador"}"#,
    r#"{"v":1,"id":"11","type":"open_in_dronte","sql":"SELECT * FROM clientes","connection":"Local facturación"}"#,
    r#"{"v":1,"id":"13","type":"mention_query","mention":{"kind":"column","table":"clientes","column":"nombre"}}"#,
    r#"{"v":1,"id":"14","type":"mention_query","mention":{"kind":"result"}}"#,
    r#"{"v":1,"id":"13","type":"mention_cards","cards":[{"mention":{"kind":"column","table":"clientes","column":"nombre"},"title":"clientes.nombre","subtitle":"local · facturacion","detail":"VARCHAR(120), admite NULL"}]}"#,
    r#"{"v":1,"id":"14","type":"mention_cards","cards":[{"mention":{"kind":"result"},"title":"Último resultado","subtitle":"local · facturacion","detail":"3 filas · 2 columnas. Las filas requieren permiso.","status":"rows_require_permission","columns":["id","nombre"]}]}"#,
    r#"{"v":1,"id":"15","type":"mention_complete","prefix":"cli"}"#,
    r#"{"v":1,"id":"15","type":"mention_candidates","candidates":[{"mention":{"kind":"table","name":"clientes"},"kind":"table","label":"clientes","detail":"local · Local facturación · facturacion"},{"mention":{"kind":"query","name":"clientes activos"},"kind":"query","label":"query:clientes activos","detail":"Informes"}]}"#,
    r#"{"v":1,"id":"31","type":"context_changed","connection_label":"Local facturación","engine":"mysql","environment":"local","database":"facturacion"}"#,
    r#"{"v":1,"id":"32","type":"context_changed","connection_label":"Producción","engine":"postgresql","environment":"production"}"#,
    r#"{"v":1,"id":"33","type":"query_finished","label":"Producción","duration_ms":12340,"rows":42,"ok":true}"#,
    r#"{"v":1,"id":"34","type":"query_finished","label":"Producción","duration_ms":11000,"ok":false,"error_masked":"Duplicate entry '?' for key 'clientes.email'"}"#,
    r#"{"v":1,"id":"35","type":"focus","context":{"connection_label":"Local facturación","sql":"SELECT * FROM clientes"}}"#,
    r#"{"v":1,"id":"36","type":"focus"}"#,
    r#"{"v":1,"id":"7","type":"error","code":"unknown_target","message":"el chat ya no está abierto"}"#,
];

pub fn revision_1_2_samples() -> Vec<Envelope> {
    vec![
        Envelope::new(
            "r1",
            Message::ProjectOpened {
                name: "facturacion".into(),
                path: "C:\\proyectos\\facturacion".into(),
            },
        ),
        Envelope::new(
            "r2",
            Message::ProjectLink {
                connection_label: Some("Local facturación".into()),
                environment: ContextEnvironment::Local,
                env_file_detected: true,
            },
        ),
        Envelope::new(
            "r3",
            Message::ProjectLink {
                connection_label: None,
                environment: ContextEnvironment::Unset,
                env_file_detected: false,
            },
        ),
        Envelope::new(
            "r4",
            Message::NewChat {
                title: "Revisar pedidos".into(),
                project: Some("facturacion".into()),
                agent: Some("claude".into()),
                prompt: Some("Revisa esta consulta lenta".into()),
                attachment: Some(Attachment {
                    query: "SELECT count(*) FROM pedidos".into(),
                    engine: "postgresql".into(),
                    columns: vec!["count".into()],
                    rows: vec![vec![Some("42".into())]],
                    note: None,
                    environment: Environment::Production,
                }),
            },
        ),
        Envelope::new(
            "r5",
            Message::NewChat {
                title: "Solo título".into(),
                project: None,
                agent: None,
                prompt: None,
                attachment: None,
            },
        ),
        Envelope::new(
            "r6",
            Message::MentionRows {
                mention: Mention::Diagram {
                    table: "clientes".into(),
                    hops: 2,
                },
                max_rows: 50,
            },
        ),
        Envelope::new(
            "r7",
            Message::ValidateSql {
                sql: "SELECT id FROM clientes".into(),
                connection: Some("Local facturación".into()),
            },
        ),
        Envelope::new(
            "r8",
            Message::SqlValidation {
                status: SqlStatus::Warning,
                issues: vec![SqlIssue {
                    message: "la columna 'nombre' no existe en 'clientes'".into(),
                    suggestion: Some("nombres".into()),
                }],
            },
        ),
        Envelope::new("r9", Message::SchemaTree { connection: None }),
        Envelope::new(
            "r10",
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
        ),
        Envelope::new(
            "r11",
            Message::CheckEntity {
                code: "struct Cliente { id: i64 }".into(),
                language: "rust".into(),
                table: Some("clientes".into()),
                connection: Some("Local facturación".into()),
            },
        ),
        Envelope::new(
            "r12",
            Message::EntityReport {
                table: "clientes".into(),
                issues: vec![EntityIssue {
                    field: "nombre".into(),
                    kind: "missing_in_code".into(),
                    detail: "VARCHAR(120) no está en la entidad".into(),
                }],
            },
        ),
        Envelope::new(
            "r13",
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
                    svg: Some("<svg xmlns=\"http://www.w3.org/2000/svg\"/>".into()),
                }],
            },
        ),
        Envelope::new(
            "r14",
            Message::MentionRows {
                mention: Mention::Result,
                max_rows: 10,
            },
        ),
        Envelope::new(
            "r15",
            Message::MentionCards {
                cards: vec![MentionCard {
                    mention: Mention::Result,
                    title: "Último resultado".into(),
                    subtitle: None,
                    detail: None,
                    status: Some("denied".into()),
                    columns: Vec::new(),
                    rows: Vec::new(),
                    svg: None,
                }],
            },
        ),
        Envelope::new(
            "r16",
            Message::MentionCards {
                cards: vec![MentionCard {
                    mention: Mention::Result,
                    title: "Último resultado".into(),
                    subtitle: None,
                    detail: Some("2 filas".into()),
                    status: None,
                    columns: vec!["id".into(), "email".into()],
                    rows: vec![vec![Some("1".into()), Some("•••".into())]],
                    svg: None,
                }],
            },
        ),
    ]
}
