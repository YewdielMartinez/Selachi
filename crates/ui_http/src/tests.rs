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
