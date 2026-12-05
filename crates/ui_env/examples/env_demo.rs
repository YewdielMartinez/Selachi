//! The environment panel over a throw-away project, for screenshots and manual checks.
//!
//! ```text
//! cargo run -p ui_env --example env_demo --release -- [dark|light] [--panel-width PX] [--size WxH]
//! ```
//!
//! It writes a project under the temp folder with fake values (`demo-valor-falso-…`): a
//! `.env.example` template, a `.env` that git would publish (the warning), a `.env.local` that
//! `.gitignore` covers, and keys that differ between them ("falta" / "sobra"). "Abrir terminal"
//! only prints how many variables it would inject: the values never reach the log.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyView, App, Application, Bounds, Context, IntoElement, ParentElement, Render, Styled, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use panel_api::{PanelCtx, PanelProvider, PanelZone, WidthClass};
use theme::{Mode, Theme};
use ui_env::EnvPanelProvider;

fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// Writes the demo project and returns its folder. Values are fake.
fn demo_project() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join("selachi-ui-env-demo");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join(".env.example"),
        "# Variables del proyecto\nAPI_URL=\nAPI_KEY=\nDATABASE_URL=\nLOG_LEVEL=\n",
    )?;
    std::fs::write(
        dir.join(".env"),
        "# Local\nAPI_URL=https://api.ejemplo.test\nAPI_KEY=demo-valor-falso-0001\nLOG_LEVEL=debug\nOLD_FLAG=1\n",
    )?;
    std::fs::write(
        dir.join(".env.local"),
        "API_KEY=demo-valor-falso-0002\nDATABASE_URL=postgres://demo-valor-falso-0003@localhost/app\n",
    )?;
    std::fs::write(dir.join(".gitignore"), "target/\n.env.local\n")?;
    // A repository so the git checks run; the first `git init` may already exist (ignored).
    let _ = std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["init", "-q"])
        .status();
    Ok(dir)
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
        .unwrap_or(330.0);
    let (w, h) = arg_value(&args, "--size")
        .and_then(|s| s.split_once('x'))
        .and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?)))
        .unwrap_or((width + 48.0, 640.0));
    let project = match demo_project() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("no se pudo preparar el proyecto de demo: {e}");
            return;
        }
    };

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
            let on_open = Rc::new(
                |root: PathBuf, vars: Vec<(String, String)>, _cx: &mut App| {
                    eprintln!(
                        "terminal en {} con {} variables (no se muestran)",
                        Path::new(&root).display(),
                        vars.len()
                    );
                },
            );
            let _ = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                move |window, cx| {
                    let provider = EnvPanelProvider::new(on_open);
                    let mut ctx =
                        PanelCtx::new(PanelZone::Right, WidthClass::from_width(width), theme);
                    ctx.project_root = Some(project.clone());
                    let panel = provider.build(ctx, window, cx);
                    cx.new(|_| Host {
                        theme,
                        width,
                        panel,
                    })
                },
            );
        });
}
