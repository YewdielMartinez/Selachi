//! Opening a file through the Windows shell: the default browser, the "Abrir con" dialog, the
//! default app, and a Markdown preview written as HTML under `%TEMP%\selachi-preview`.
//!
//! The command lines are built by pure functions so the tests check them without spawning
//! anything. The only process ever started is `rundll32.exe`, which hands the target to the shell
//! (`url.dll,FileProtocolHandler` or `shell32.dll,OpenAs_RunDLL`). Its arguments go through
//! `std::process::Command`, so no `cmd.exe` quoting is involved.

use std::fs;
use std::path::{Path, PathBuf};

use gpui::{Entity, EventEmitter};
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, html};
use theme::{Mode, Theme};
use ui_kit::{Icon, MenuItem};

use crate::event::ViewerEvent;
use crate::reveal::reveal_in_explorer;

/// One entry of the file menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenAction {
    /// Opens the file itself in the default browser (`file:///` URL).
    Browser,
    /// Renders a Markdown file to HTML and opens that in the default browser.
    MarkdownPreview,
    /// The Windows "Abrir con" dialog.
    OpenWith,
    /// The file's default application.
    DefaultApp,
}

impl OpenAction {
    /// Every action, in menu order.
    pub const ALL: [Self; 4] = [
        Self::Browser,
        Self::MarkdownPreview,
        Self::OpenWith,
        Self::DefaultApp,
    ];

    /// Stable id, used in the menu row ids.
    pub fn id(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::MarkdownPreview => "preview",
            Self::OpenWith => "open-with",
            Self::DefaultApp => "default-app",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Browser => "Abrir en el navegador",
            Self::MarkdownPreview => "Vista previa en el navegador",
            Self::OpenWith => "Abrir con…",
            Self::DefaultApp => "Abrir con la app predeterminada",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Browser => Icon::Link,
            Self::MarkdownPreview => Icon::Snippet,
            Self::OpenWith => Icon::Layers,
            Self::DefaultApp => Icon::ArrowUpRight,
        }
    }
}

/// Extensions the browser can show on its own.
const BROWSER_EXTENSIONS: &[&str] = &[
    "html", "htm", "svg", "pdf", "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "avif", "xml",
    "json", "txt",
];

fn extension_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

/// `.md` / `.markdown`: the file gets a rendered preview instead of the raw browser view.
pub fn is_markdown(path: &Path) -> bool {
    matches!(extension_lower(path).as_deref(), Some("md" | "markdown"))
}

/// What the file menu offers for the file `path`. Folders get nothing (see the tree).
pub fn actions_for(path: &Path) -> Vec<OpenAction> {
    let mut out = Vec::new();
    if is_markdown(path) {
        out.push(OpenAction::MarkdownPreview);
    } else if extension_lower(path).is_some_and(|e| BROWSER_EXTENSIONS.contains(&e.as_str())) {
        out.push(OpenAction::Browser);
    }
    out.push(OpenAction::OpenWith);
    out.push(OpenAction::DefaultApp);
    out
}

/// A `file:///` URL for an absolute Windows or Unix path. Separators become `/`, every byte
/// outside the unreserved set (plus `/` and the drive `:`) is percent-encoded, so spaces, accents,
/// `#` and `?` survive. A UNC path (`\\server\share`) becomes `file://server/share`.
pub fn file_url(path: &Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/");
    if let Some(unc) = p.strip_prefix("//") {
        format!("file://{}", percent_encode(unc))
    } else if p.starts_with('/') {
        format!("file://{}", percent_encode(&p))
    } else {
        format!("file:///{}", percent_encode(&p))
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Inverse of [`percent_encode`] for the `%XX` escapes found in Markdown link destinations.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A process to start, with its arguments as they go to `CreateProcess` (no shell).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellCommand {
    pub program: &'static str,
    pub args: Vec<String>,
}

/// Hands `target` (a URL or a path) to the shell's default handler for it.
pub fn default_handler_command(target: &str) -> ShellCommand {
    ShellCommand {
        program: "rundll32.exe",
        args: vec![
            "url.dll,FileProtocolHandler".to_string(),
            target.to_string(),
        ],
    }
}

/// The Windows "Abrir con" dialog for `path`.
pub fn open_with_command(path: &Path) -> ShellCommand {
    ShellCommand {
        program: "rundll32.exe",
        args: vec![
            "shell32.dll,OpenAs_RunDLL".to_string(),
            path.display().to_string(),
        ],
    }
}

/// Where the Markdown preview of `source` is written: stable per file, so re-opening rewrites it.
pub fn preview_path(source: &Path) -> PathBuf {
    std::env::temp_dir().join("selachi-preview").join(format!(
        "{:016x}.html",
        fnv1a64(source.to_string_lossy().as_bytes())
    ))
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A relative image or link destination, resolved against the Markdown file's folder. Absolute
/// paths, URLs, `data:` and in-page anchors are returned unchanged.
fn resolve_dest(base: &Path, dest: &str) -> String {
    let external = dest.is_empty()
        || dest.starts_with('#')
        || dest.contains("://")
        || dest.starts_with("data:")
        || dest.starts_with("mailto:")
        || dest.starts_with("file:");
    if external {
        return dest.to_string();
    }
    let decoded = percent_decode(dest);
    if Path::new(&decoded).is_absolute() {
        file_url(Path::new(&decoded))
    } else {
        file_url(&base.join(decoded))
    }
}

/// `#rrggbb` of a theme color (alpha is dropped: the preview is an opaque page).
fn css(c: gpui::Rgba) -> String {
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", ch(c.r), ch(c.g), ch(c.b))
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The HTML page of a Markdown document. Relative image and link targets are resolved against
/// `base_dir`; the colors come from `theme`, so the page is light or dark with the app.
pub fn markdown_preview_html(src: &str, base_dir: &Path, title: &str, theme: &Theme) -> String {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let events = Parser::new_ext(src, options).map(|ev| match ev {
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Image {
            link_type,
            dest_url: CowStr::from(resolve_dest(base_dir, &dest_url)),
            title,
            id,
        }),
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Link {
            link_type,
            dest_url: CowStr::from(resolve_dest(base_dir, &dest_url)),
            title,
            id,
        }),
        other => other,
    });
    let mut body = String::new();
    html::push_html(&mut body, events);

    let c = &theme.colors;
    let scheme = if matches!(theme.mode, Mode::Light) {
        "light"
    } else {
        "dark"
    };
    format!(
        r#"<!DOCTYPE html>
<html lang="es"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<style>
html {{ background: {bg}; color: {text}; color-scheme: {scheme}; }}
body {{ margin: 0; font: 16px/1.6 "Segoe UI", system-ui, sans-serif; }}
main {{ max-width: 860px; margin: 0 auto; padding: 32px 24px 64px; }}
a {{ color: {accent}; }}
img {{ max-width: 100%; height: auto; }}
code, pre {{ font-family: Consolas, "Cascadia Mono", monospace; }}
code {{ background: {surface}; padding: 0.1em 0.3em; border-radius: 4px; }}
pre {{ background: {surface}; padding: 12px 14px; border-radius: 8px; overflow-x: auto; }}
pre code {{ padding: 0; background: none; }}
blockquote {{ margin: 0; padding-left: 14px; border-left: 3px solid {border}; color: {muted}; }}
table {{ border-collapse: collapse; }}
th, td {{ border: 1px solid {border}; padding: 6px 10px; }}
hr {{ border: 0; border-top: 1px solid {border}; }}
</style></head>
<body><main>
{body}</main></body></html>
"#,
        title = escape_html(title),
        bg = css(c.bg),
        text = css(c.text),
        muted = css(c.muted),
        accent = css(c.accent),
        surface = css(c.surface_2),
        border = css(c.outline_soft),
        scheme = scheme,
        body = body,
    )
}

/// Writes the preview of the Markdown file `source` and returns the HTML file's path.
fn write_preview(source: &Path, theme: &Theme) -> Result<PathBuf, String> {
    let text =
        fs::read_to_string(source).map_err(|e| format!("No se pudo leer el archivo: {e}"))?;
    let base = source.parent().unwrap_or(Path::new(""));
    let title = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let html = markdown_preview_html(&text, base, &title, theme);
    let out = preview_path(source);
    if let Some(dir) = out.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("No se pudo crear la vista previa: {e}"))?;
    }
    fs::write(&out, html).map_err(|e| format!("No se pudo escribir la vista previa: {e}"))?;
    Ok(out)
}

/// Runs `action` on `path`. Returns a message for the user when it cannot be done. Spawns the
/// shell handler without waiting for it.
pub fn open_in_shell(action: OpenAction, path: &Path, theme: &Theme) -> Result<(), String> {
    let command = match action {
        OpenAction::Browser => default_handler_command(&file_url(path)),
        OpenAction::MarkdownPreview => {
            let html = write_preview(path, theme)?;
            default_handler_command(&file_url(&html))
        }
        OpenAction::OpenWith => open_with_command(path),
        OpenAction::DefaultApp => default_handler_command(&path.display().to_string()),
    };
    spawn(&command).map_err(|e| format!("No se pudo abrir {}: {e}", path.display()))
}

#[cfg(windows)]
fn spawn(command: &ShellCommand) -> std::io::Result<()> {
    std::process::Command::new(command.program)
        .args(&command.args)
        .spawn()
        .map(|_| ())
}

#[cfg(not(windows))]
fn spawn(command: &ShellCommand) -> std::io::Result<()> {
    let _ = command;
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "solo disponible en Windows",
    ))
}

/// The file-menu rows for `path`, each opening it through [`open_in_shell`]. A failure is sent to
/// the host as [`ViewerEvent::Hint`].
pub fn file_menu_items<T>(path: &Path, theme: Theme, this: &Entity<T>) -> Vec<MenuItem>
where
    T: EventEmitter<ViewerEvent> + 'static,
{
    let mut items: Vec<MenuItem> = actions_for(path)
        .into_iter()
        .map(|action| {
            let this = this.clone();
            let path = path.to_path_buf();
            MenuItem::action(format!("open-{}", action.id()), action.label())
                .icon(action.icon())
                .on_select(move |_, cx| {
                    if let Err(message) = open_in_shell(action, &path, &theme) {
                        this.update(cx, |_, cx| cx.emit(ViewerEvent::Hint { message }));
                    }
                })
        })
        .collect();
    // Reveal the open file in Windows Explorer (works for every body: text, image, binary/hex…).
    let reveal_this = this.clone();
    let reveal_path = path.to_path_buf();
    items.push(
        MenuItem::action("open-reveal", "Mostrar en el explorador")
            .icon(Icon::Folder)
            .on_select(move |_, cx| {
                let this = reveal_this.clone();
                let path = reveal_path.clone();
                // Spawn off the UI thread; `explorer.exe` never blocks the frame.
                cx.spawn(async move |cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { reveal_in_explorer(&path, false) })
                        .await;
                    if let Err(e) = result {
                        this.update(cx, |_, cx| {
                            cx.emit(ViewerEvent::Hint {
                                message: format!("No se pudo abrir el Explorador de archivos: {e}"),
                            })
                        })
                        .ok();
                    }
                })
                .detach();
            }),
    );
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::ViewerEvent;
    use gpui::AppContext as _;

    /// Minimal host for the menu: only needs to be able to receive `ViewerEvent`s.
    struct Sink;
    impl EventEmitter<ViewerEvent> for Sink {}

    #[gpui::test]
    async fn the_menu_offers_reveal_in_explorer(cx: &mut gpui::TestAppContext) {
        let sink = cx.update(|cx| cx.new(|_| Sink));
        let items = file_menu_items(Path::new(r"C:\proj\README.md"), Theme::dark(), &sink);
        let ids: Vec<&str> = items
            .iter()
            .filter_map(|i| match i {
                MenuItem::Action(a) => Some(a.id.as_ref()),
                _ => None,
            })
            .collect();
        assert!(ids.contains(&"open-reveal"), "{ids:?}");
        let reveal = items
            .iter()
            .find_map(|i| match i {
                MenuItem::Action(a) if a.id.as_ref() == "open-reveal" => Some(a),
                _ => None,
            })
            .expect("the reveal item is present");
        assert_eq!(reveal.label.as_ref(), "Mostrar en el explorador");
    }

    #[test]
    fn file_urls_encode_spaces_accents_and_reserved_bytes() {
        let url = file_url(Path::new(r"C:\Users\ana\Mi carpeta\año 1#2?.html"));
        assert_eq!(
            url,
            "file:///C:/Users/ana/Mi%20carpeta/a%C3%B1o%201%232%3F.html"
        );
    }

    #[test]
    fn unc_and_unix_paths() {
        assert_eq!(
            file_url(Path::new(r"\\servidor\compartido\x.htm")),
            "file://servidor/compartido/x.htm"
        );
        assert_eq!(
            file_url(Path::new("/home/ana/a.svg")),
            "file:///home/ana/a.svg"
        );
    }

    #[test]
    fn browser_command_hands_the_url_to_the_shell_without_quoting() {
        let cmd = default_handler_command("file:///C:/Mi%20carpeta/a.html");
        assert_eq!(cmd.program, "rundll32.exe");
        assert_eq!(
            cmd.args,
            [
                "url.dll,FileProtocolHandler",
                "file:///C:/Mi%20carpeta/a.html"
            ]
        );
    }

    #[test]
    fn open_with_shows_the_dialog_for_the_path() {
        let cmd = open_with_command(Path::new(r"C:\Program Files\app\nota.txt"));
        assert_eq!(cmd.program, "rundll32.exe");
        assert_eq!(
            cmd.args,
            [
                "shell32.dll,OpenAs_RunDLL",
                r"C:\Program Files\app\nota.txt"
            ]
        );
    }

    #[test]
    fn menu_offers_the_browser_only_for_browsable_files() {
        let names = |p: &str| -> Vec<OpenAction> { actions_for(Path::new(p)) };
        assert_eq!(
            names("a.HTML"),
            [
                OpenAction::Browser,
                OpenAction::OpenWith,
                OpenAction::DefaultApp
            ]
        );
        assert_eq!(
            names("notas.md"),
            [
                OpenAction::MarkdownPreview,
                OpenAction::OpenWith,
                OpenAction::DefaultApp
            ]
        );
        assert_eq!(
            names("main.rs"),
            [OpenAction::OpenWith, OpenAction::DefaultApp]
        );
    }

    #[test]
    fn markdown_renders_blocks_and_tables() {
        let theme = Theme::dark();
        let src = "# Título\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n~~tachado~~\n";
        let html = markdown_preview_html(src, Path::new(r"C:\proj"), "n.md", &theme);
        assert!(html.contains("<h1>Título</h1>"), "{html}");
        assert!(html.contains("<table>"), "{html}");
        assert!(html.contains("<del>tachado</del>"), "{html}");
        assert!(html.contains("<title>n.md</title>"));
    }

    #[test]
    fn relative_images_resolve_against_the_markdown_folder() {
        let theme = Theme::light();
        let src = "![logo](img/logo%20a.png)\n\n[otro](https://ejemplo.com) [ancla](#x)";
        let html = markdown_preview_html(src, Path::new(r"C:\proj"), "n.md", &theme);
        assert!(
            html.contains(r#"src="file:///C:/proj/img/logo%20a.png""#),
            "{html}"
        );
        assert!(html.contains(r#"href="https://ejemplo.com""#), "{html}");
        assert!(html.contains(r##"href="#x""##), "{html}");
    }

    #[test]
    fn the_page_takes_its_colors_from_the_theme() {
        let dark = markdown_preview_html("x", Path::new("."), "t", &Theme::dark());
        assert!(dark.contains("color-scheme: dark"));
        assert!(dark.contains(&css(Theme::dark().colors.bg)));
        let light = markdown_preview_html("x", Path::new("."), "t", &Theme::light());
        assert!(light.contains("color-scheme: light"));
        assert!(light.contains(&css(Theme::light().colors.bg)));
    }

    #[test]
    fn the_title_is_escaped() {
        let html = markdown_preview_html("", Path::new("."), "<b>&</b>", &Theme::dark());
        assert!(html.contains("<title>&lt;b&gt;&amp;&lt;/b&gt;</title>"));
    }

    #[test]
    fn preview_path_is_stable_per_file_and_inside_the_temp_folder() {
        let a = preview_path(Path::new(r"C:\proj\a.md"));
        assert_eq!(a, preview_path(Path::new(r"C:\proj\a.md")));
        assert_ne!(a, preview_path(Path::new(r"C:\proj\b.md")));
        assert!(a.starts_with(std::env::temp_dir().join("selachi-preview")));
        assert_eq!(a.extension().and_then(|e| e.to_str()), Some("html"));
    }
}
