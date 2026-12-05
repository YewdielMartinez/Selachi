//! The notes panel over invented notes (screenshots of the panel in a side column).
//!
//! ```text
//! cargo run -p ui_notes --example notes_demo -- [dark|light] [--width 330] [--open] [--preview]
//! ```
//!
//! Writes its demo project and global folder under the temp dir (never the user's data): a project
//! `proyecto/.selachi/notes` with a few notes, and a `global` folder with "Bandeja" captures.
//! `--open` opens the first note in the editor, `--preview` shows its rendered Markdown.

use std::fs;
use std::path::{Path, PathBuf};

use gpui::{
    AnyView, App, Application, Bounds, Context, IntoElement, Render, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, size,
};
use panel_api::{PanelCtx, PanelProvider, PanelZone, WidthClass};
use theme::{Mode, Theme};
use ui_notes::{NoteScope, NotesModel, NotesPanel, NotesPanelProvider};

struct Host {
    theme: Theme,
    width: f32,
    panel: AnyView,
}

impl Render for Host {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        div()
            .size_full()
            .bg(t.colors.bg)
            .flex()
            .justify_center()
            .child(div().w(px(self.width)).h_full().child(self.panel.clone()))
    }
}

fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// Invented notes: nothing private.
fn seed(root: &Path) -> (PathBuf, PathBuf) {
    let _ = fs::remove_dir_all(root);
    let project = root.join("proyecto");
    let global = root.join("global");
    let notes = project.join(".selachi").join("notes");
    fs::create_dir_all(&notes).ok();
    fs::create_dir_all(&global).ok();
    fs::write(
        notes.join("Plan de release.md"),
        "---\npinned: true\n---\n# Plan de release\n\n- Migrar la base de datos\n- Revisar [[Ideas]] pendientes\n- Probar el instalador en Windows 11\n",
    )
    .ok();
    fs::write(
        notes.join("Ideas.md"),
        "# Ideas\n\nPanel de notas con búsqueda instantánea.\n\nEnlaces: [[Plan de release]] y [[Diario]].\n",
    )
    .ok();
    fs::write(
        notes.join("Bugs del parser.md"),
        "# Bugs del parser\n\n1. Los acentos se parten en la última línea.\n2. El caret salta al pegar.\n",
    )
    .ok();
    fs::write(
        global.join("Bandeja 2026-12-04 0930.md"),
        "# 2026-12-04 09:30\n\nComprar café para la demo.\n",
    )
    .ok();
    fs::write(
        global.join("Diario.md"),
        "# Diario\n\n**Hoy**: cerré la revisión de `git` y empecé el panel de notas.\n\n- [x] Buscador\n- [ ] Vista previa\n",
    )
    .ok();
    (project, global)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = if args.iter().any(|a| a == "light") {
        Mode::Light
    } else {
        Mode::Dark
    };
    let width: f32 = arg_value(&args, "--width")
        .and_then(|w| w.parse().ok())
        .unwrap_or(330.0);
    let open = args.iter().any(|a| a == "--open");
    let preview = args.iter().any(|a| a == "--preview");
    let root = std::env::temp_dir().join("selachi-notes-demo");
    let (project, global) = seed(&root);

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
            let model = cx.new(|_| NotesModel::new(global.clone()));
            let bounds = Bounds::centered(None, size(px(width + 40.0), px(640.0)), cx);
            let _ = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                move |window, cx| {
                    let provider = NotesPanelProvider::new(model.clone());
                    let ctx = PanelCtx::new(PanelZone::Right, WidthClass::from_width(width), theme)
                        .with_cwd(project.clone())
                        .with_project_root(project.clone());
                    let panel = provider.build(ctx, window, cx);
                    if (open || preview)
                        && let Ok(p) = panel.clone().downcast::<NotesPanel>()
                    {
                        let path = project.join(".selachi/notes/Ideas.md");
                        p.update(cx, |p, cx| {
                            p.open_note(path, NoteScope::Project, window, cx);
                            if preview {
                                p.set_preview(true, cx);
                            }
                        });
                    }
                    cx.new(|_| Host {
                        theme,
                        width,
                        panel,
                    })
                },
            );
            cx.activate(true);
        });
}
