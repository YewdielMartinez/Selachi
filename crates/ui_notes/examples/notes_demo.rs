//! The notes panel over invented notes (screenshots of the panel in a side column).
//!
//! ```text
//! cargo run -p ui_notes --example notes_demo -- [dark|light] [--width 330] [--open] [--preview]
//!     [--slash] [--table] [--shortcuts] [--bold] [--assigned]
//! ```
//!
//! Writes its demo project and global folder under `SELACHI_DATA_DIR` (or `C:\tmp\ex-data-C`),
//! never the user's data: a project `.selachi/notes` with checklists, and a `global` folder with
//! "Bandeja" captures.
//! `--open` opens the first note in the editor, `--preview` shows its rendered Markdown;
//! `--slash` opens the `/` menu, `--table` inserts an aligned 3×3 table, `--shortcuts` opens the
//! Markdown shortcuts sheet, `--bold` bolds a word leaving it selected and `--assigned` seeds a
//! task marked with its agent thread (and its `selachi://thread/<id>` link).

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
fn seed(root: &Path, assigned: bool) -> (PathBuf, PathBuf) {
    let _ = fs::remove_dir_all(root);
    let project = root.join("proyecto");
    let global = root.join("global");
    let notes = project.join(".selachi").join("notes");
    fs::create_dir_all(&notes).ok();
    fs::create_dir_all(&global).ok();
    let release_first = if assigned {
        "- [ ] Migrar la base de datos (agente: Migrar la base de datos) [#2](selachi://thread/2)"
    } else {
        "- [ ] Migrar la base de datos"
    };
    fs::write(
        notes.join("Plan de release.md"),
        format!(
            "---\npinned: true\n---\n# Plan de release\n\n{release_first}\n- [x] Revisar [[Ideas]] pendientes\n- [ ] Probar el instalador en Windows 11\n"
        ),
    )
    .ok();
    fs::write(
        notes.join("Ideas.md"),
        "# Ideas\n\nPanel de notas con búsqueda instantánea.\n\nEnlaces: [[Plan de release]] y [[Diario]].\n\n- [ ] Enviar una nota al chat\n",
    )
    .ok();
    fs::write(
        notes.join("Bugs del parser.md"),
        "# Bugs del parser\n\n1. Los acentos se parten en la última línea.\n2. El caret salta al pegar.\n\n- [ ] Añadir un caso con CRLF\n",
    )
    .ok();
    fs::write(notes.join("Comandos.md"), "Comandos rápidos\n\n").ok();
    fs::write(notes.join("Presupuesto.md"), "Presupuesto trimestral\n\n").ok();
    fs::write(
        notes.join("Formato.md"),
        "Hoy reviso el editor en Markdown.\n",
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
    let slash = args.iter().any(|a| a == "--slash");
    let table = args.iter().any(|a| a == "--table");
    let shortcuts = args.iter().any(|a| a == "--shortcuts");
    let bold = args.iter().any(|a| a == "--bold");
    let assigned = args.iter().any(|a| a == "--assigned");
    // Disposable data for the screenshots; never the user's notes.
    let root = std::env::var_os("SELACHI_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\tmp\ex-data-C"));
    let (project, global) = seed(&root, assigned);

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
                    if (open || preview || slash || table || shortcuts || bold)
                        && let Ok(p) = panel.clone().downcast::<NotesPanel>()
                    {
                        let file = if table {
                            "Presupuesto.md"
                        } else if slash {
                            "Comandos.md"
                        } else if bold {
                            "Formato.md"
                        } else {
                            "Ideas.md"
                        };
                        let path = project.join(".selachi/notes").join(file);
                        p.update(cx, |p, cx| {
                            p.open_note(path, NoteScope::Project, window, cx);
                            if preview {
                                p.set_preview(true, cx);
                            }
                            if table {
                                p.insert_table_now(3, 3, cx);
                            }
                            if bold {
                                // "reviso" in "Hoy reviso el editor…": bytes 4..10.
                                p.bold_range_now(4..10, cx);
                            }
                            if shortcuts {
                                p.toggle_shortcuts(cx);
                            }
                            if slash {
                                p.type_text("/", cx);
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
