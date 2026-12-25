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
        managed: None,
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

#[gpui::test]
async fn dronte_entry_appears_disabled_and_toggle_registers_for_agents(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join(".claude.json"),
        r#"{"mcpServers":{"mio":{"command":"x"}}}"#,
    )
    .unwrap();
    let local = tmp.path().join("Local");
    let exe = local.join("Programs").join("Dronte").join("dronte.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, "fake").unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "[dronte]\nenabled = true\n").unwrap();

    let model: Entity<McpModel> = cx.new(|_| McpModel::new());
    model.update(cx, |m, _| m.set_config_path(cfg_path.clone()));
    let paths = mcp_svc::DiscoveryPaths::new(Some(home.clone()), None).with_dronte(
        None,
        false,
        Some(local),
    );
    model.update(cx, |m, cx| m.ensure_discovery(paths, cx));
    for _ in 0..200 {
        cx.run_until_parked();
        if model.read_with(cx, |m, _| m.is_discovered()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(model.read_with(cx, |m, _| m.is_discovered()));
    let dronte = model
        .read_with(cx, |m, _| {
            m.servers().iter().find(|s| s.managed.is_some()).cloned()
        })
        .expect("Dronte entry when dronte.exe exists");
    assert_eq!(dronte.name, mcp_svc::DRONTE_DISPLAY_NAME);
    assert_eq!(
        dronte.managed.map(|m| m.enabled),
        Some(false),
        "off by default"
    );
    assert_eq!(
        dronte.transport,
        mcp_svc::Transport::Stdio {
            command: exe.display().to_string(),
            args: vec!["--mcp".into()]
        }
    );

    model.update(cx, |m, cx| {
        m.set_managed_enabled(mcp_svc::ManagedKind::Dronte, true, cx)
    });
    for _ in 0..200 {
        cx.run_until_parked();
        let txt = std::fs::read_to_string(home.join(".claude.json")).unwrap();
        if txt.contains("\"dronte\"") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    cx.run_until_parked();
    assert!(
        model.read_with(cx, |m, _| m
            .servers()
            .iter()
            .any(|s| s.managed.is_some_and(|md| md.enabled))),
        "row switch reflects on"
    );
    let claude = std::fs::read_to_string(home.join(".claude.json")).unwrap();
    assert!(
        claude.contains("\"dronte\"") && claude.contains("\"--mcp\""),
        "{claude}"
    );
    assert!(
        claude.contains("\"mio\""),
        "other servers survive: {claude}"
    );
    let cfg = store::Config::load_from(&cfg_path).unwrap().config;
    assert!(cfg.dronte.mcp_enabled);

    model.update(cx, |m, cx| {
        m.set_managed_enabled(mcp_svc::ManagedKind::Dronte, false, cx)
    });
    for _ in 0..200 {
        cx.run_until_parked();
        let txt = std::fs::read_to_string(home.join(".claude.json")).unwrap();
        if !txt.contains("\"dronte\"") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let claude = std::fs::read_to_string(home.join(".claude.json")).unwrap();
    assert!(!claude.contains("\"dronte\""), "{claude}");
    assert!(claude.contains("\"mio\""));
    let cfg = store::Config::load_from(&cfg_path).unwrap().config;
    assert!(!cfg.dronte.mcp_enabled);
}

#[gpui::test]
fn quetzal_is_listed_off_and_its_switch_registers_and_removes_it(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(".claude.json"), "{}").unwrap();
    let local = tmp.path().join("Local");
    let exe = local.join("Programs").join("Quetzal").join("quetzal.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, "fake").unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();

    let model: Entity<McpModel> = cx.new(|_| McpModel::new());
    model.update(cx, |m, _| m.set_config_path(cfg_path.clone()));
    let paths = mcp_svc::DiscoveryPaths::new(Some(home.clone()), None).with_dronte(
        None,
        false,
        Some(local),
    );
    model.update(cx, |m, cx| m.ensure_discovery(paths, cx));
    let wait = |cx: &mut TestAppContext, done: &dyn Fn(&mut TestAppContext) -> bool| {
        for _ in 0..400 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("timed out");
    };
    wait(cx, &|cx| model.read_with(cx, |m, _| m.is_discovered()));
    let row = model
        .read_with(cx, |m, _| {
            m.servers().iter().find(|s| s.managed.is_some()).cloned()
        })
        .expect("Quetzal entry when quetzal.exe exists");
    assert_eq!(row.name, mcp_svc::QUETZAL_DISPLAY_NAME);
    assert_eq!(row.managed.map(|m| m.enabled), Some(false), "off by default");

    let claude = home.join(".claude.json");
    let registered = |_: &mut TestAppContext| {
        std::fs::read_to_string(&claude).is_ok_and(|t| t.contains("\"quetzal\""))
    };
    model.update(cx, |m, cx| {
        m.set_managed_enabled(mcp_svc::ManagedKind::Quetzal, true, cx)
    });
    wait(cx, &registered);
    let cfg = store::Config::load_from(&cfg_path).unwrap().config;
    assert!(cfg.quetzal.mcp_enabled && !cfg.dronte.mcp_enabled);

    model.update(cx, |m, cx| {
        m.set_managed_enabled(mcp_svc::ManagedKind::Quetzal, false, cx)
    });
    wait(cx, &|cx| !registered(cx));
    assert!(!store::Config::load_from(&cfg_path).unwrap().config.quetzal.mcp_enabled);
}
