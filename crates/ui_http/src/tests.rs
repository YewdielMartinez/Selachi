//! Panel tests: file discovery, loading a project, and one end-to-end run against a local
//! `TcpListener` (never an external network) that also checks the masked history.

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::thread;

use gpui::{Entity, TestAppContext, VisualTestContext};
use panel_api::{PanelCtx, PanelZone, WidthClass};
use theme::Theme;
use ui_kit::testing::{click_id, open_window};

use crate::view::{HttpPanel, accepts_path, format_bytes};

fn context(root: &Path) -> PanelCtx {
    PanelCtx::new(PanelZone::Right, WidthClass::Regular, Theme::dark()).with_project_root(root)
}

fn open_panel<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    data_dir: Option<PathBuf>,
) -> (Entity<HttpPanel>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        cx.text_system().add_fonts(theme::fonts::embedded()).ok();
    });
    let ctx = context(root);
    let (panel, vcx) = open_window(cx, move |_, cx| HttpPanel::with_data_dir(ctx, data_dir, cx));
    vcx.run_until_parked();
    (panel, vcx)
}

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    dir
}

fn serve_json() -> (String, thread::JoinHandle<()>) {
    let body = br#"{"ok":true,"items":[1,2,3]}"#;
    let mut response = Vec::new();
    response.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
    response.extend_from_slice(b"Content-Type: application/json\r\n");
    response.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    response.extend_from_slice(b"Connection: close\r\n\r\n");
    response.extend_from_slice(body);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let _ = stream.write_all(&response);
        let _ = stream.flush();
    });
    (format!("http://{addr}/hello"), handle)
}

#[test]
fn byte_sizes_are_human_readable() {
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(1023), "1023 B");
    assert_eq!(format_bytes(2048), "2.0 kB");
    assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");
}

#[test]
fn palette_guard_accepts_only_http_files() {
    assert!(accepts_path(Path::new("a.http")));
    assert!(accepts_path(Path::new("a.rest")));
    assert!(!accepts_path(Path::new("a.json")));
}

#[gpui::test]
async fn the_panel_lists_the_project_requests(cx: &mut TestAppContext) {
    let dir = project(&[(
        "api.http",
        "# @name uno\nGET http://example.com/uno\n\n### dos\nPOST http://example.com/dos\n",
    )]);
    let (panel, vcx) = open_panel(cx, dir.path(), None);

    let names = panel.read_with(vcx, |panel, _| {
        panel.state.doc().map(|doc| {
            doc.requests()
                .iter()
                .map(|r| r.display_name())
                .collect::<Vec<_>>()
        })
    });
    assert_eq!(names, Some(vec!["uno".to_string(), "dos".to_string()]));
    assert_eq!(
        panel.read_with(vcx, |panel, _| panel.state.selected()),
        Some(0)
    );
}

#[gpui::test]
async fn running_a_request_shows_the_response_and_masks_the_history(cx: &mut TestAppContext) {
    let (url, server) = serve_json();
    let dir = project(&[(
        "api.http",
        &format!("GET {url}\nAuthorization: Bearer super-secret-0123456789\n"),
    )]);
    let data = tempfile::tempdir().unwrap();
    let (panel, vcx) = open_panel(cx, dir.path(), Some(data.path().to_path_buf()));

    click_id(vcx, "http-play-0");
    vcx.run_until_parked();
    server.join().unwrap();

    let (status, body, history) = panel.read_with(vcx, |panel, _| {
        let run = panel.state.run().expect("a response is stored");
        let (status, body) = match &run.outcome {
            crate::state::Outcome::Ok(result) => (Some(result.status), result.body_text()),
            crate::state::Outcome::Err(message) => (None, message.clone()),
        };
        (status, body, panel.state.history().len())
    });
    assert_eq!(status, Some(200));
    assert!(body.contains("\"ok\":true"));
    assert_eq!(history, 1, "the run was recorded");

    let text = std::fs::read_to_string(data.path().join("http-history.json")).unwrap();
    assert!(!text.contains("super-secret-0123456789"));
    assert!(text.contains("api.http"));
    assert!(text.contains(&url));
}

#[gpui::test]
async fn an_empty_project_explains_what_to_do(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (panel, vcx) = open_panel(cx, dir.path(), None);
    assert!(panel.read_with(vcx, |panel, _| panel.state.doc().is_none()));
    assert!(panel.read_with(vcx, |panel, _| panel.state.files().is_empty()));
}

#[gpui::test]
async fn a_postman_collection_loads_its_folders_and_environments(cx: &mut TestAppContext) {
    let dir = project(&[
        (
            "demo.postman_collection.json",
            r#"{
              "info": { "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json", "name": "Demo" },
              "item": [
                {
                  "name": "Carpeta",
                  "item": [
                    { "name": "Listar", "request": { "method": "GET", "url": "http://example.com/users" } }
                  ]
                }
              ]
            }"#,
        ),
        (
            "dev.postman_environment.json",
            r#"{ "name": "Dev", "values": [ { "key": "base", "value": "http://dev", "enabled": true } ] }"#,
        ),
    ]);
    let (panel, vcx) = open_panel(cx, dir.path(), None);

    let (postman, names, envs, vars) = panel.read_with(vcx, |panel, _| {
        let doc = panel.state.doc().expect("collection loaded");
        let names = doc
            .requests()
            .iter()
            .map(|request| request.display_name())
            .collect::<Vec<_>>();
        let envs = doc
            .envs
            .list
            .iter()
            .map(|env| env.name.clone())
            .collect::<Vec<_>>();
        let vars = panel.state.env_vars();
        (doc.postman, names, envs, vars)
    });
    assert!(postman);
    assert_eq!(names, vec!["Carpeta / Listar".to_string()]);
    assert!(envs.contains(&"Dev".to_string()));
    assert_eq!(vars.len(), 1);
    assert_eq!(vars[0].name, "base");
    assert_eq!(vars[0].value, "http://dev");
}

#[gpui::test]
async fn right_click_on_a_request_row_opens_its_menu_and_the_dots_button_too(
    cx: &mut TestAppContext,
) {
    let dir = project(&[(
        "api.http",
        "GET http://example.com/uno\n\n### dos\nPOST http://example.com/dos\n",
    )]);
    let (_panel, vcx) = open_panel(cx, dir.path(), None);
    let row = ui_kit::testing::bounds_of(vcx, "ctx-http-req-1").expect("row painted");
    vcx.simulate_mouse_down(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    assert!(ui_kit::testing::bounds_of(vcx, "ctx-http-req-1-menu-copy-url").is_some());
    // The "..." button opens the same menu of row 0.
    ui_kit::testing::click_id(vcx, "http-req-0-more");
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    assert!(ui_kit::testing::bounds_of(vcx, "ctx-http-req-0-menu-run").is_some());
}

#[gpui::test]
async fn a_chat_draft_loads_as_a_scratch_document_and_writes_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (panel, vcx) = open_panel(cx, dir.path(), None);
    assert!(panel.read_with(vcx, |panel, _| panel.state.doc().is_none()));

    let request = http_core::from_curl(
        "curl -X POST 'https://api.example.com/items' -H 'Content-Type: application/json' -d '{\"a\":1}'",
    )
    .unwrap();
    vcx.update(|_, cx| crate::launch::load_scratch(cx, request));
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let (scratch, label, method, body) = panel.read_with(vcx, |panel, _| {
        let doc = panel.state.doc().expect("the draft loaded");
        (
            doc.scratch,
            doc.path.to_string_lossy().into_owned(),
            doc.requests()[0].method.clone(),
            doc.requests()[0].body.clone(),
        )
    });
    assert!(scratch);
    assert_eq!(label, crate::state::SCRATCH_LABEL);
    assert_eq!(method, "POST");
    assert_eq!(body.as_deref(), Some("{\"a\":1}"));
    assert_eq!(
        panel.read_with(vcx, |panel, _| panel.state.selected()),
        Some(0)
    );
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "the draft never touches the disk"
    );
}

#[gpui::test]
async fn importing_writes_selects_and_reports(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (panel, vcx) = open_panel(cx, dir.path(), None);
    let curl = "curl -X POST https://api.test/x -H 'A: b' -d 'hola'".to_string();

    panel.update(vcx, |panel, cx| {
        panel.start_import(crate::view::Import::Text(curl), cx)
    });
    vcx.run_until_parked();

    let expected = dir.path().join("http").join("api-test.http");
    assert!(expected.exists());
    let (path, requests, notice, files) = panel.read_with(vcx, |panel, _| {
        (
            panel.state.doc().map(|doc| doc.path.clone()),
            panel.state.doc().map_or(0, |doc| doc.requests().len()),
            panel.state.notice().map(str::to_string),
            panel.state.files().to_vec(),
        )
    });
    assert_eq!(path, Some(expected.clone()));
    assert_eq!(requests, 1);
    assert!(files.contains(&expected));
    assert!(notice.unwrap().starts_with("Importadas 1 petición"));

    panel.update(vcx, |panel, cx| {
        panel.start_import(crate::view::Import::Text("no soy nada".into()), cx)
    });
    vcx.run_until_parked();
    let notice = panel.read_with(vcx, |panel, _| panel.state.notice().map(str::to_string));
    assert!(notice.unwrap().contains("formato"));
}
