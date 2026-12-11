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

/// One canned JSON response; the join handle gives back the raw request that was received.
fn serve_once(body: &'static str) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        let mut buf = [0u8; 4096];
        // Read the head and, for a POST, the form body that follows it.
        loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            request.push_str(&String::from_utf8_lossy(&buf[..n]));
            let done = match request.split_once("\r\n\r\n") {
                Some((head, rest)) => {
                    let wanted = head
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    rest.len() >= wanted
                }
                None => false,
            };
            if done {
                break;
            }
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body.as_bytes());
        let _ = stream.flush();
        request
    });
    (format!("http://{addr}"), handle)
}

#[gpui::test]
async fn oauth2_and_assertions_run_end_to_end_without_leaking_secrets(cx: &mut TestAppContext) {
    let (auth, auth_server) = serve_once(r#"{"access_token":"tok-abc-123","expires_in":3600}"#);
    let (api, api_server) = serve_once(r#"{"ok":true,"items":[1,2]}"#);
    let dir = project(&[(
        "api.http",
        &format!(
            "@secret = shh-secret-value\n\n### list\nGET {api}/hello\n# @assert status == 200\n# @assert $.ok == true\n# @assert $.items[0] == 9\n# @oauth2 token_url={auth}/token client_id=cid client_secret={{{{secret}}}} scope=read write\n"
        ),
    )]);
    let data = tempfile::tempdir().unwrap();
    let (panel, vcx) = open_panel(cx, dir.path(), Some(data.path().to_path_buf()));
    panel.update(vcx, |panel, cx| {
        panel.state.toggle_editor();
        cx.notify();
    });
    vcx.run_until_parked();

    click_id(vcx, "http-play-0");
    vcx.run_until_parked();
    let token_request = auth_server.join().unwrap();
    let api_request = api_server.join().unwrap().to_ascii_lowercase();

    assert!(token_request.starts_with("POST /token"));
    assert!(token_request.contains("grant_type=client_credentials"));
    assert!(token_request.contains("client_secret=shh-secret-value"));
    assert!(token_request.contains("scope=read+write"));
    assert!(api_request.contains("authorization: bearer tok-abc-123"));

    let (verdicts, shown_auth) = panel.read_with(vcx, |panel, _| {
        let run = panel.state.run().expect("a response is stored");
        let auth = run
            .prepared
            .headers
            .iter()
            .find(|(name, _)| name == "Authorization")
            .map(|(_, value)| value.clone());
        (
            run.asserts.iter().map(|a| (a.source.clone(), a.passed)).collect::<Vec<_>>(),
            auth,
        )
    });
    assert_eq!(
        verdicts,
        vec![
            ("status == 200".to_string(), true),
            ("$.ok == true".to_string(), true),
            ("$.items[0] == 9".to_string(), false),
        ]
    );
    assert_eq!(shown_auth.as_deref(), Some("Bearer <token OAuth2>"));

    let history = std::fs::read_to_string(data.path().join("http-history.json")).unwrap();
    assert!(!history.contains("tok-abc-123"));
    assert!(!history.contains("shh-secret-value"));

    // "Copiar como…": the same resolved request as code.
    panel.update(vcx, |panel, cx| {
        panel.copy_as(http_core::CodeFormat::Python, cx)
    });
    let clip = vcx.read_from_clipboard().and_then(|item| item.text()).unwrap();
    assert!(clip.starts_with("import requests"));
    assert!(clip.contains(&format!("{api}/hello")));
    assert!(!clip.contains("tok-abc-123"));
}

#[gpui::test]
async fn auth_and_assertion_edits_are_written_to_the_http_file(cx: &mut TestAppContext) {
    use crate::view::editor::Edit;
    let dir = project(&[(
        "api.http",
        "### one\nGET http://x/a\nAccept: */*\n\n### two\nPOST http://x/b\n\n{\"a\":1}\n",
    )]);
    let (panel, vcx) = open_panel(cx, dir.path(), None);
    panel.update(vcx, |panel, cx| {
        panel.state.toggle_editor();
        panel.state.select(1);
        cx.notify();
    });
    vcx.run_until_parked();

    panel.update(vcx, |panel, cx| {
        panel.apply_edit(Edit::Bearer(Some("{{token}}".into())), cx);
        panel.apply_edit(Edit::Asserts(vec!["status in 2xx".into(), "$.ok exists".into()]), cx);
    });
    let text = std::fs::read_to_string(dir.path().join("api.http")).unwrap();
    let file = http_core::parse(&text);
    assert_eq!(file.requests.len(), 2);
    assert!(file.requests[0].asserts.is_empty());
    assert_eq!(file.requests[1].asserts, vec!["status in 2xx", "$.ok exists"]);
    assert!(
        file.requests[1]
            .headers
            .contains(&("Authorization".to_string(), "Bearer {{token}}".to_string()))
    );
    assert_eq!(file.requests[1].body.as_deref(), Some("{\"a\":1}"));
    // The panel re-read the file and kept the selection.
    let (selected, asserts) = panel.read_with(vcx, |panel, _| {
        (
            panel.state.selected(),
            panel.state.doc().unwrap().requests()[1].asserts.clone(),
        )
    });
    assert_eq!(selected, Some(1));
    assert_eq!(asserts.len(), 2);

    panel.update(vcx, |panel, cx| {
        panel.apply_edit(
            Edit::OAuth(Some(http_core::OAuth2 {
                token_url: "http://auth/token".into(),
                client_id: "id".into(),
                client_secret: "{{secret}}".into(),
                scope: "a".into(),
            })),
            cx,
        );
        panel.apply_edit(Edit::Bearer(None), cx);
        panel.apply_edit(Edit::Asserts(Vec::new()), cx);
    });
    let text = std::fs::read_to_string(dir.path().join("api.http")).unwrap();
    let file = http_core::parse(&text);
    assert!(file.requests[1].asserts.is_empty());
    assert!(file.requests[1].headers.is_empty());
    assert_eq!(file.requests[1].oauth2.as_ref().unwrap().client_secret, "{{secret}}");

    // A file that changed on disk is not overwritten blindly.
    std::fs::write(dir.path().join("api.http"), "GET http://other\n").unwrap();
    panel.update(vcx, |panel, cx| {
        panel.apply_edit(Edit::Bearer(Some("x".into())), cx)
    });
    assert_eq!(
        std::fs::read_to_string(dir.path().join("api.http")).unwrap(),
        "GET http://other\n"
    );
    let notice = panel.read_with(vcx, |panel, _| panel.state.notice().map(str::to_string));
    assert!(notice.unwrap().contains("cambió en disco"));
}
