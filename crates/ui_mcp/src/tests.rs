//! The model's search/status rules and one real window that renders the list and filters it.

use std::path::PathBuf;

use gpui::{AppContext as _, Entity, Focusable, TestAppContext};
use mcp_svc::{Agent, Inspection, McpServer, McpSource, ParamInfo, ToolInfo, Transport};
use panel_api::{PanelCtx, PanelZone, WidthClass};
use theme::Theme;
use ui_kit::testing::{bounds_of, open_window, type_text};

use crate::model::{McpModel, Status};
use crate::view::McpPanel;

fn server(name: &str, agent: Agent, transport: Transport) -> McpServer {
    McpServer {
        name: name.to_string(),
        source: McpSource::new(agent, PathBuf::from("C:/home/.mcp.json"), None),
        transport,
        env_keys: Vec::new(),
        header_keys: Vec::new(),
    }
}

fn stdio(name: &str) -> McpServer {
    server(
        name,
        Agent::ClaudeCode,
        Transport::Stdio {
            command: "npx".into(),
            args: vec!["-y".into(), "demo".into()],
        },
    )
}

fn ctx() -> PanelCtx {
    PanelCtx::new(PanelZone::Right, WidthClass::Regular, Theme::dark())
}

#[test]
fn search_matches_names_sources_and_inspected_tools() {
    let mut model = McpModel::new();
    model.seed(vec![
        stdio("buscador"),
        server(
            "base",
            Agent::Gemini,
            Transport::Http {
                url: "https://db.test/mcp".into(),
            },
        ),
    ]);
    assert_eq!(model.visible().len(), 2);

    model.set_query("db.test");
    assert_eq!(model.visible()[0].name, "base");

    model.set_query("gemini");
    assert_eq!(model.visible()[0].name, "base");

    model.set_query("leer");
    assert!(
        model.visible().is_empty(),
        "without an inspection the tool name is unknown"
    );
    model.set_status(
        "C:/home/.mcp.json::::buscador",
        Status::Ok(Inspection {
            tools: vec![ToolInfo {
                name: "leer_archivo".into(),
                description: Some("Lee un archivo del disco".into()),
                params: vec![ParamInfo {
                    name: "path".into(),
                    type_name: "string".into(),
                    required: true,
                }],
            }],
            ..Inspection::default()
        }),
    );
    assert_eq!(model.visible()[0].name, "buscador");
}

#[test]
fn status_labels_are_spanish() {
    assert_eq!(Status::Uninspected.label(), "sin inspeccionar");
    assert_eq!(Status::Loading.label(), "inspeccionando…");
    assert_eq!(Status::Ok(Inspection::default()).label(), "ok");
    assert_eq!(Status::Error("x".into()).label(), "error");
    assert_eq!(Status::RequiresLogin("x".into()).label(), "requiere login");
    assert!(Status::RequiresLogin("401".into()).detail().is_some());
}

#[gpui::test]
async fn the_list_renders_and_the_search_filters(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.text_system().add_fonts(theme::fonts::embedded()).ok();
    });
    let servers = vec![
        stdio("docs"),
        server(
            "database",
            Agent::Codex,
            Transport::Http {
                url: "https://db.test/mcp".into(),
            },
        ),
    ];
    let docs_key = servers[0].key();
    let database_key = servers[1].key();
    let model: Entity<McpModel> = cx.new(|_| {
        let mut model = McpModel::new();
        model.seed(servers);
        model
    });
    let model_view = model.clone();
    let (panel, vcx) = open_window(cx, move |_, cx| McpPanel::new(ctx(), model, cx));
    vcx.run_until_parked();

    assert!(
        bounds_of(vcx, &format!("mcp-server-{docs_key}")).is_some(),
        "the first server is painted"
    );
    assert!(
        bounds_of(vcx, &format!("mcp-server-{database_key}")).is_some(),
        "the second server is painted"
    );

    let search = panel.read_with(vcx, |panel, _| panel.search.clone());
    let focus = search.read_with(vcx, |field, cx| field.focus_handle(cx));
    vcx.update(|window, _| window.focus(&focus));
    type_text(vcx, "database");
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let visible = model_view.read_with(vcx, |model, _| model.visible_keys());
    assert_eq!(visible, vec![database_key.clone()]);
    assert!(
        bounds_of(vcx, &format!("mcp-server-{database_key}")).is_some(),
        "the matching row is still painted"
    );
}
