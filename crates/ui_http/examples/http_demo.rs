//! The API Runner panel over a throw-away project and a local mock server, for screenshots and
//! manual checks.
//!
//! ```text
//! cargo run -p ui_http --example http_demo --release -- [dark|light] [--panel-width PX] [--size WxH]
//! ```
//!
//! It starts a tiny HTTP server on `127.0.0.1` that answers JSON, writes a project under the temp
//! folder with an `api.http` (two requests, variables and an environment) and asks the panel to run
//! the first request through the palette hand-off. No external network is used.

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::thread;

use gpui::{
    AnyView, App, Application, Bounds, Context, IntoElement, ParentElement, Render, Styled, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use panel_api::{PanelCtx, PanelZone, WidthClass};
use theme::{Mode, Theme};
use ui_http::{HttpPanel, launch};

fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// A local server that answers every request with the same JSON document.
fn mock_server() -> std::io::Result<(String, thread::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let handle = thread::spawn(move || {
        let body = br#"{"ok":true,"service":"api-demo","users":[{"id":1,"name":"Ada","role":"admin"},{"id":2,"name":"Grace","role":"dev"}],"meta":{"page":1,"total":2}}"#;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let mut response = Vec::new();
            response.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
            response.extend_from_slice(b"Content-Type: application/json\r\n");
            response.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
            response.extend_from_slice(b"Connection: close\r\n\r\n");
            response.extend_from_slice(body);
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        }
    });
    Ok((format!("http://{addr}"), handle))
}

fn demo_project(base: &str) -> std::io::Result<(PathBuf, PathBuf)> {
    let root = std::env::temp_dir().join("selachi-ui-http-demo");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root)?;
    let data = root.join("data");
    let file = root.join("api.http");
    std::fs::write(
        &file,
        format!(
            "@base = {base}\n\n\
             # @name listar usuarios\n\
             GET {{{{base}}}}/users\n\
             Accept: application/json\n\
             \n\
             ### crear usuario\n\
             # @name crear usuario\n\
             POST {{{{base}}}}/users\n\
             Content-Type: application/json\n\
             \n\
             {{\"name\": \"Ada\", \"role\": \"admin\"}}\n"
        ),
    )?;
    std::fs::write(
        root.join("http-env.json"),
        r#"{ "$shared": { "api": "demo" }, "dev": { "token": "local" }, "prod": { "api": "https://example.test" } }"#,
    )?;
    Ok((root, data))
}

struct Host {
    theme: Theme,
    width: f32,
    panel: AnyView,
}

impl Render for Host {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(self.theme.colors.bg)
            .p(px(16.0))
            .child(div().w(px(self.width)).h_full().child(self.panel.clone()))
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = if args.iter().any(|a| a == "light") {
        Mode::Light
    } else {
        Mode::Dark
    };
    let width = arg_value(&args, "--panel-width")
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(480.0);
    let (w, h) = arg_value(&args, "--size")
        .and_then(|s| s.split_once('x'))
        .and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?)))
        .unwrap_or((width + 48.0, 720.0));

    let (base, _server) = match mock_server() {
        Ok(server) => server,
        Err(e) => {
            eprintln!("no se pudo levantar el servidor de demo: {e}");
            return;
        }
    };
    let (project, data) = match demo_project(&base) {
        Ok(paths) => paths,
        Err(e) => {
            eprintln!("no se pudo preparar el proyecto de demo: {e}");
            return;
        }
    };
    let file = project.join("api.http");

    Application::new()
        .with_assets(ui_kit::Assets)
        .run(move |cx: &mut App| {
            if let Err(e) = cx.text_system().add_fonts(theme::fonts::embedded()) {
                eprintln!("fonts: {e}");
            }
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let theme = Theme::for_mode(mode);
            let bounds = Bounds::centered(None, size(px(w), px(h)), cx);
            let project_for_window = project.clone();
            let data_for_window = data.clone();
            let file_for_window = file.clone();
            let _ = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                move |_window, cx| {
                    let mut ctx =
                        PanelCtx::new(PanelZone::Right, WidthClass::from_width(width), theme);
                    ctx.project_root = Some(project_for_window.clone());
                    launch(cx, file_for_window.clone(), 0);
                    let panel: AnyView = cx
                        .new(|cx| HttpPanel::with_data_dir(ctx, Some(data_for_window.clone()), cx))
                        .into();
                    cx.new(|_| Host {
                        theme,
                        width,
                        panel,
                    })
                },
            );
        });
}
