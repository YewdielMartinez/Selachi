//! Markdown for assistant text: parsing with `viewer_svc::markdown_blocks`, code blocks
//! highlighted with `viewer_svc::highlight_text`, rendered with plain gpui elements. Tonal
//! surfaces only (no divider lines). The parse is lazy and cached per row ([`MdBody`]), so a
//! frame never parses twice.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, ElementId, FontStyle, FontWeight, HighlightStyle,
    InteractiveText, IntoElement, ParentElement as _, Pixels, SharedString, StrikethroughStyle,
    Styled as _, StyledText, TextRun, Window, canvas, div, prelude::*, px, relative,
};
use theme::{Mode, Radius, Rgba, Theme, rgb};
use ui_kit::{
    ContextMenu, ContextMenuHandle, Gap, Icon, MenuItem, Segments, SelectableText, SelectionGroup,
    icon,
};

use crate::tint::{self, Tone};
use viewer_svc::{
    HighlightKind, Lang, MdAlign, MdBlock, MdInline, MdListItem, MdTable, highlight_text,
    markdown_blocks,
};

/// Code blocks bigger than this are shown without colors (keeps streaming cheap).
const MAX_HIGHLIGHT_BYTES: usize = 24 * 1024;

thread_local! {
    /// One persistent `ContextMenuHandle` per code block `(row id base, code ordinal)`, so the
    /// "⋯" button opens the block's menu across repaints without keeping it in `ChatView`.
    static CODE_MENUS: RefCell<HashMap<(usize, usize), ContextMenuHandle>> =
        RefCell::new(HashMap::new());
}

/// The `⋯` menu handle of the code block `ordinal` of the row `id_base`.
fn code_menu_handle(id_base: usize, ordinal: usize) -> ContextMenuHandle {
    CODE_MENUS.with(|menus| {
        let mut menus = menus.borrow_mut();
        if menus.len() > 1024 {
            menus.clear();
        }
        menus.entry((id_base, ordinal)).or_default().clone()
    })
}

/// Which candidate paths exist. The first time a path is seen it is checked once (`stat`) and the
/// answer is kept for the life of the view, so a frame never stats the same path twice and the
/// check never runs in a paint loop.
#[derive(Default)]
pub struct PathCache {
    known: RefCell<HashMap<PathBuf, bool>>,
}

impl PathCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `path` should be painted as a link (exists on disk). Cached.
    pub fn linkable(&self, path: &Path) -> bool {
        if let Some(exists) = self.known.borrow().get(path) {
            return *exists;
        }
        let exists = path.exists();
        self.known.borrow_mut().insert(path.to_path_buf(), exists);
        exists
    }
}

/// `selachi-file:` URL of an absolute path, with its `:line[:col]` suffix.
fn file_url(path: &Path, line: Option<u32>, col: Option<u32>) -> String {
    let p = path.display().to_string();
    match (line, col) {
        (Some(l), Some(c)) => format!("selachi-file:{p}:{l}:{c}"),
        (Some(l), None) => format!("selachi-file:{p}:{l}"),
        _ => format!("selachi-file:{p}"),
    }
}

/// File paths in `text` that exist on disk (relative ones resolved against `cwd`), with the
/// `selachi-file:` URL a click needs. Without `cwd`/`cache` it falls back to the lexical detector
/// (used by tests), which does not check existence.
pub fn file_links(
    text: &str,
    cwd: Option<&Path>,
    cache: Option<&PathCache>,
) -> Vec<(Range<usize>, String)> {
    match (cwd, cache) {
        (Some(cwd), Some(cache)) => viewer_svc::find_paths(text, cwd)
            .into_iter()
            .filter(|m| cache.linkable(&m.path))
            .map(|m| {
                let url = file_url(&m.path, m.line, m.col);
                (m.range, url)
            })
            .collect(),
        _ => tint::find_paths(text)
            .into_iter()
            .map(|p| {
                let url = p.url();
                (p.range, url)
            })
            .collect(),
    }
}

/// Local image files of a parsed document (`![alt](path)` blocks), resolved against `cwd`. Remote
/// URLs are skipped; only existing local images are returned.
pub fn local_images(parsed: &ParsedMd, cwd: &Path) -> Vec<PathBuf> {
    fn walk(blocks: &[MdBlock], cwd: &Path, out: &mut Vec<PathBuf>) {
        for b in blocks {
            match b {
                MdBlock::Image { src, .. } => {
                    let raw = Path::new(src);
                    let path = if raw.is_absolute() {
                        raw.to_path_buf()
                    } else {
                        cwd.join(raw)
                    };
                    if path.is_file() && !out.contains(&path) {
                        out.push(path);
                    }
                }
                MdBlock::List { items, .. } => {
                    for item in items {
                        walk(&item.blocks, cwd, out);
                    }
                }
                MdBlock::Quote(inner) => walk(inner, cwd, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&parsed.blocks, cwd, &mut out);
    out
}

/// Highlight spans of one code block, per line (line-relative byte ranges).
pub type LineSpans = Vec<(Range<usize>, HighlightKind)>;

/// A fenced code block found while walking the document, with its colors.
#[derive(Clone, Debug, Default)]
pub struct CodeHl {
    pub lines: Vec<LineSpans>,
    /// Nothing but commands (a shell block or a block with no language): it gets the "Ejecutar"
    /// action.
    pub runnable: bool,
}

/// Blocks plus the highlight of each code block in document order.
#[derive(Clone, Debug, Default)]
pub struct ParsedMd {
    pub blocks: Vec<MdBlock>,
    pub code: Vec<CodeHl>,
}

/// The "Probar en API" action a fenced block offers, if any. `http` / `rest` blocks are read as
/// `.http` files; `bash`, `sh`, `shell`, `powershell`, `cmd` (and blocks with no language) only
/// when their first word is `curl`.
pub fn api_block_kind(lang: Option<&str>, text: &str) -> Option<crate::hub::ApiRequestKind> {
    use crate::hub::ApiRequestKind;
    let name = lang
        .unwrap_or("")
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let body = text.trim_start();
    if body.is_empty() {
        return None;
    }
    if name == "http" || name == "rest" {
        return Some(ApiRequestKind::Http);
    }
    let shell = name.is_empty()
        || matches!(
            name.as_str(),
            "bash" | "sh" | "shell" | "zsh" | "powershell" | "pwsh" | "cmd"
        );
    if !shell {
        return None;
    }
    let first = body.lines().next().unwrap_or("").trim_start();
    let mut parts = first.splitn(2, char::is_whitespace);
    let command = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("");
    if rest.trim().is_empty() {
        return None;
    }
    if command.eq_ignore_ascii_case("curl") || command.eq_ignore_ascii_case("curl.exe") {
        Some(ApiRequestKind::Curl)
    } else {
        None
    }
}

/// SQL dialects whose code blocks offer «Abrir en Dronte»: `sql`, `mysql`, `postgresql`,
/// `tsql` and `sqlite` (first word of the block's language, case-insensitive).
pub fn dronte_sql_block(lang: Option<&str>) -> bool {
    let name = lang
        .unwrap_or("")
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "sql" | "mysql" | "postgresql" | "tsql" | "sqlite"
    )
}

/// `(ordinal, language, text)` of every code block, depth first in document order.
pub fn code_blocks(blocks: &[MdBlock]) -> Vec<(usize, String, String)> {
    fn walk(blocks: &[MdBlock], out: &mut Vec<(usize, String, String)>) {
        for b in blocks {
            match b {
                MdBlock::CodeBlock { lang, text } => {
                    out.push((out.len(), lang.clone().unwrap_or_default(), text.clone()))
                }
                MdBlock::List { items, .. } => items.iter().for_each(|i| walk(&i.blocks, out)),
                MdBlock::Quote(inner) => walk(inner, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(blocks, &mut out);
    out
}

/// Parses `text` and highlights its code blocks. Shell blocks, and blocks with no language that
/// are only commands, are coloured by the shell tokenizer (no grammar is needed for them); the
/// other languages by their tree-sitter grammar.
pub fn parse_markdown(text: &str) -> ParsedMd {
    let blocks = markdown_blocks(text);
    let code = code_blocks(&blocks)
        .into_iter()
        .map(|(_, lang, body)| {
            let name = lang
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let shell = tint::is_shell_lang(&name);
            let commands = (shell || name.is_empty()) && tint::is_command_block(&body, shell);
            let lines = if body.len() > MAX_HIGHLIGHT_BYTES {
                Vec::new()
            } else if shell || commands {
                shell_spans(&body, shell)
            } else {
                match Lang::from_name(&name) {
                    Some(l) => highlight_text(l.id(), &body),
                    None => Vec::new(),
                }
            };
            CodeHl {
                lines,
                runnable: commands,
            }
        })
        .collect();
    ParsedMd { blocks, code }
}

/// Highlight spans of a shell block: the tokens of its command lines, in the colours of the
/// inline commands (see [`tone_kind`]). Paths and the rest stay plain.
fn shell_spans(body: &str, explicit: bool) -> Vec<LineSpans> {
    tint::tokenize_shell_block(body, explicit)
        .into_iter()
        .map(|line| {
            line.into_iter()
                .map(|(r, t)| (r, tone_kind(t)))
                .filter(|(_, k)| *k != HighlightKind::Plain)
                .collect()
        })
        .collect()
}

/// The highlight class of a command token: a code block and an inline command share colours.
fn tone_kind(tone: Tone) -> HighlightKind {
    match tone {
        Tone::Command => HighlightKind::Function,
        Tone::Subcommand => HighlightKind::Type,
        Tone::Flag => HighlightKind::Property,
        Tone::Str => HighlightKind::String,
        Tone::Var => HighlightKind::Constant,
        Tone::Operator => HighlightKind::Operator,
        Tone::Comment => HighlightKind::Comment,
        Tone::Path | Tone::Added | Tone::Removed => HighlightKind::Plain,
    }
}

/// Text of an assistant block with its lazily parsed Markdown. Cheap to clone.
#[derive(Clone)]
pub struct MdBody {
    text: Rc<str>,
    parsed: Rc<OnceCell<ParsedMd>>,
}

impl std::fmt::Debug for MdBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MdBody")
            .field("len", &self.text.len())
            .finish()
    }
}

impl MdBody {
    pub fn new(text: String) -> Self {
        Self {
            text: text.into(),
            parsed: Rc::new(OnceCell::new()),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Parses on first use.
    pub fn parsed(&self) -> &ParsedMd {
        self.parsed.get_or_init(|| parse_markdown(&self.text))
    }
}

// ---------------------------------------------------------------------------------------------
// Inline flattening
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: bool,
}

impl InlineStyle {
    fn is_plain(&self) -> bool {
        *self == InlineStyle::default()
    }
}

/// Inline content as one string plus styled ranges, link ranges and the inline code spans that
/// are file paths (`crate::paths`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlatInline {
    pub text: String,
    pub runs: Vec<(Range<usize>, InlineStyle)>,
    pub links: Vec<(Range<usize>, String)>,
    /// Inline code that is a path, with its `:line[:col]` suffix and its range in `text`.
    pub paths: Vec<crate::paths::FlatPath>,
}

pub fn flatten(inlines: &[MdInline]) -> FlatInline {
    let mut out = FlatInline::default();
    walk(inlines, InlineStyle::default(), None, &mut out);
    out
}

fn push(out: &mut FlatInline, s: &str, style: InlineStyle, link: Option<&str>) -> Range<usize> {
    let start = out.text.len();
    if s.is_empty() {
        return start..start;
    }
    out.text.push_str(s);
    let range = start..out.text.len();
    if !style.is_plain() {
        out.runs.push((range.clone(), style));
    }
    if let Some(url) = link {
        match out.links.last_mut() {
            Some((r, u)) if r.end == start && u == url => r.end = range.end,
            _ => out.links.push((range.clone(), url.to_owned())),
        }
    }
    range
}

fn walk(inlines: &[MdInline], style: InlineStyle, link: Option<&str>, out: &mut FlatInline) {
    for i in inlines {
        match i {
            MdInline::Text(t) => {
                push(out, t, style, link);
            }
            MdInline::Code(t) => {
                let linked = link.is_some() || style.link;
                let range = push(
                    out,
                    t,
                    InlineStyle {
                        code: true,
                        ..style
                    },
                    link,
                );
                // Inline code that reads as a path is remembered here (purely lexically) so the
                // renderer can paint it as a tinted, clickable chip. Code inside a link is left
                // alone: the link's own URL wins.
                if !linked
                    && !t.is_empty()
                    && let Some(p) = crate::paths::detect(t)
                {
                    let suffix = p.suffix.map(|s| range.start + s.start..range.start + s.end);
                    out.paths.push(crate::paths::FlatPath {
                        range,
                        suffix,
                        path: p.path,
                        line: p.line,
                        col: p.col,
                    });
                }
            }
            MdInline::Emph(c) => walk(
                c,
                InlineStyle {
                    italic: true,
                    ..style
                },
                link,
                out,
            ),
            MdInline::Strong(c) => walk(
                c,
                InlineStyle {
                    bold: true,
                    ..style
                },
                link,
                out,
            ),
            MdInline::Strike(c) => walk(
                c,
                InlineStyle {
                    strike: true,
                    ..style
                },
                link,
                out,
            ),
            MdInline::Link { url, children } => walk(
                children,
                InlineStyle {
                    link: true,
                    ..style
                },
                Some(url),
                out,
            ),
            MdInline::Image { alt, .. } => {
                push(out, &format!("[{alt}]"), style, link);
            }
            MdInline::SoftBreak => {
                push(out, " ", style, link);
            }
            MdInline::HardBreak => {
                push(out, "\n", style, link);
            }
        }
    }
}

/// Links worth opening from a click: web and mail only.
pub fn is_openable(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    u.starts_with("http://") || u.starts_with("https://") || u.starts_with("mailto:")
}

// ---------------------------------------------------------------------------------------------
// Colors
// ---------------------------------------------------------------------------------------------

/// Color of a highlight class (the theme's ANSI palette, never the brand accent). `None` = text.
pub fn color_for(kind: HighlightKind, theme: &Theme) -> Option<Rgba> {
    let a = |i: usize| rgb(theme.terminal.ansi[i]);
    let light = theme.mode == Mode::Light;
    let pick = |dark: usize, light_ix: usize| if light { a(light_ix) } else { a(dark) };
    Some(match kind {
        HighlightKind::Keyword => pick(5, 5),
        HighlightKind::String => pick(2, 2),
        HighlightKind::Comment => theme.colors.outline,
        HighlightKind::Function => pick(12, 4),
        HighlightKind::Type => pick(3, 3),
        HighlightKind::Number => pick(1, 1),
        HighlightKind::Constant => pick(9, 1),
        HighlightKind::Property => pick(6, 6),
        HighlightKind::Operator => theme.colors.muted,
        HighlightKind::Punctuation => theme.colors.outline,
        HighlightKind::Tag => pick(1, 1),
        HighlightKind::Attribute => pick(11, 3),
        HighlightKind::Variable | HighlightKind::Plain => return None,
    })
}

// ---------------------------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------------------------

/// Everything block rendering needs besides the blocks.
pub struct MdRender<'a> {
    pub theme: Theme,
    pub parsed: &'a ParsedMd,
    /// Base of the element ids (unique per row).
    pub id_base: usize,
    next_id: Cell<usize>,
    next_code: Cell<usize>,
    /// Order of the next table in the document (keys its resizable column widths).
    next_table: Cell<usize>,
    in_list: Cell<bool>,
    /// Selection of the message, when the text is selectable.
    group: Option<SelectionGroup>,
    /// Text of every selectable segment, in document order (the group's copy source).
    segs: RefCell<Segments>,
    /// How the next segment joins the previous one in a copy.
    gap: Cell<Gap>,
    /// Base of relative file paths, when the document belongs to a thread.
    cwd: Option<PathBuf>,
    /// Existence cache for the links (see [`PathCache`]).
    cache: Option<Rc<PathCache>>,
    /// Where the "Ejecutar" action of a command block sends its command (see [`RunCode`]).
    run: Option<RunCode>,
    /// "Buscar en el hilo": occurrences of the query get the match tint (see `crate::find_bar`).
    highlight: Option<crate::find_bar::Highlight>,
    /// Whether Dronte is present: SQL blocks offer «Abrir en Dronte» (disabled with a tooltip
    /// otherwise).
    dronte_present: bool,
}

/// Sends the command of a code block to a terminal (the host's `OpenInTerminal`). Given to the
/// render of a thread's text, so the command blocks get the "Ejecutar" button.
pub type RunCode = Rc<dyn Fn(&str, &mut Window, &mut App)>;

impl<'a> MdRender<'a> {
    pub fn new(theme: Theme, parsed: &'a ParsedMd, id_base: usize) -> Self {
        Self {
            theme,
            parsed,
            id_base,
            next_id: Cell::new(0),
            next_code: Cell::new(0),
            next_table: Cell::new(0),
            in_list: Cell::new(false),
            group: None,
            segs: RefCell::new(Segments::new()),
            gap: Cell::new(Gap::Block),
            cwd: None,
            cache: None,
            run: None,
            highlight: None,
            dronte_present: false,
        }
    }

    /// Resolves relative paths against `cwd` and paints only those in `cache` that exist.
    pub fn with_links(mut self, cwd: PathBuf, cache: Rc<PathCache>) -> Self {
        self.cwd = Some(cwd);
        self.cache = Some(cache);
        self
    }

    /// Gives the command blocks their "Ejecutar" action (`None`: no action).
    pub fn with_run(mut self, run: Option<RunCode>) -> Self {
        self.run = run;
        self
    }

    /// Tints the occurrences of the find query where the text is painted.
    pub fn with_highlight(mut self, highlight: Option<crate::find_bar::Highlight>) -> Self {
        self.highlight = highlight;
        self
    }

    /// Whether Dronte is present: SQL code blocks then offer «Abrir en Dronte».
    pub fn with_dronte(mut self, present: bool) -> Self {
        self.dronte_present = present;
        self
    }

    /// Makes every text run of the document selectable through `group`.
    pub fn with_group(mut self, group: SelectionGroup) -> Self {
        self.group = Some(group);
        self
    }

    /// Registers `text` as the next segment of the selection (document order) and returns its
    /// index; `None` when the document is not selectable.
    fn seg(&self, text: &str) -> Option<usize> {
        self.group.as_ref()?;
        let gap = self.gap.replace(Gap::Line);
        Some(self.segs.borrow_mut().push(text.to_owned(), gap))
    }

    /// A new block starts: its first segment is separated from the previous one by a blank line
    /// (list items stay on consecutive lines).
    fn block_start(&self) {
        if !self.in_list.get() {
            self.gap.set(Gap::Block);
        }
    }

    /// A fresh element id: `(kind, row id_base)` plus the ordinal of the node in the row. A tuple,
    /// never an arithmetic mix of the two, so two rows can not collide however many nodes they have.
    fn id(&self, kind: &'static str) -> ElementId {
        let i = self.next_id.get();
        self.next_id.set(i + 1);
        ElementId::NamedChild(
            Box::new(ElementId::named_usize(kind, self.id_base)),
            SharedString::from(i.to_string()),
        )
    }
}

/// Renders the whole document (not selectable: for read-only notes like the update screen).
pub fn render_md(parsed: &ParsedMd, theme: Theme, id_base: usize) -> AnyElement {
    let r = MdRender::new(theme, parsed, id_base);
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .children(parsed.blocks.iter().map(|b| render_block(b, &r)))
        .into_any_element()
}

/// Renders the whole document with selectable text: drag, double / triple click, `Ctrl+C`,
/// `Ctrl+A` inside the returned container (keyboard focusable, owned by `group`). The selection
/// spans every block (paragraphs, lists, tables, code lines); links still open on a plain click.
pub fn render_md_selectable(
    parsed: &ParsedMd,
    theme: Theme,
    id_base: usize,
    group: &SelectionGroup,
) -> AnyElement {
    let r = MdRender::new(theme, parsed, id_base).with_group(group.clone());
    let blocks: Vec<AnyElement> = parsed.blocks.iter().map(|b| render_block(b, &r)).collect();
    group.set_segments(r.segs.take());
    group
        .container(ElementId::named_usize("md-sel", id_base), &theme)
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .children(blocks)
        .into_any_element()
}

/// [`render_md_selectable`], resolving relative file paths against `cwd` and linking only the
/// ones that exist (`cache` keeps the checks off the paint path). `run` gives the command blocks
/// their "Ejecutar" action.
#[allow(dead_code)]
pub fn render_md_selectable_in(
    parsed: &ParsedMd,
    theme: Theme,
    id_base: usize,
    group: &SelectionGroup,
    cwd: &Path,
    cache: &Rc<PathCache>,
    run: Option<RunCode>,
) -> AnyElement {
    render_md_selectable_in_hl(parsed, theme, id_base, group, cwd, cache, run, None, false)
}

/// [`render_md_selectable_in`] with the find-bar tint over the matching spans and whether
/// Dronte is present (SQL blocks' «Abrir en Dronte» action).
#[allow(clippy::too_many_arguments)]
pub fn render_md_selectable_in_hl(
    parsed: &ParsedMd,
    theme: Theme,
    id_base: usize,
    group: &SelectionGroup,
    cwd: &Path,
    cache: &Rc<PathCache>,
    run: Option<RunCode>,
    highlight: Option<crate::find_bar::Highlight>,
    dronte_present: bool,
) -> AnyElement {
    let r = MdRender::new(theme, parsed, id_base)
        .with_group(group.clone())
        .with_links(cwd.to_path_buf(), cache.clone())
        .with_run(run)
        .with_highlight(highlight)
        .with_dronte(dronte_present);
    let blocks: Vec<AnyElement> = parsed.blocks.iter().map(|b| render_block(b, &r)).collect();
    group.set_segments(r.segs.take());
    group
        .container(ElementId::named_usize("md-sel", id_base), &theme)
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .children(blocks)
        .into_any_element()
}

/// Plain text (the user's own message) as one selectable segment, with its file paths as links.
#[allow(dead_code)]
pub fn render_plain_selectable(
    text: &str,
    theme: Theme,
    id_base: usize,
    group: &SelectionGroup,
    cwd: &Path,
    cache: &Rc<PathCache>,
) -> AnyElement {
    render_plain_selectable_hl(text, theme, id_base, group, cwd, cache, None)
}

/// [`render_plain_selectable`] with the find-bar tint over the matching spans.
#[allow(clippy::too_many_arguments)]
pub fn render_plain_selectable_hl(
    text: &str,
    theme: Theme,
    id_base: usize,
    group: &SelectionGroup,
    cwd: &Path,
    cache: &Rc<PathCache>,
    highlight: Option<crate::find_bar::Highlight>,
) -> AnyElement {
    let mut segs = Segments::new();
    let seg = segs.push(text.to_owned(), Gap::Block);
    group.set_segments(segs);
    let links = file_links(text, Some(cwd), Some(cache));
    let accent = theme.colors.accent;
    let mut styles: Vec<(Range<usize>, HighlightStyle)> = links
        .iter()
        .map(|(r, _)| {
            (
                r.clone(),
                HighlightStyle {
                    color: Some(accent.into()),
                    underline: Some(gpui::UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(accent.into()),
                        wavy: false,
                    }),
                    ..HighlightStyle::default()
                },
            )
        })
        .collect();
    if let Some(hl) = &highlight {
        let bg = crate::find_bar::tint(&theme);
        styles.extend(hl.ranges(text).into_iter().map(|r| {
            (
                r,
                HighlightStyle {
                    background_color: Some(bg.into()),
                    ..HighlightStyle::default()
                },
            )
        }));
    }
    group
        .container(ElementId::named_usize("md-plain", id_base), &theme)
        .w_full()
        .min_w_0()
        .child(
            SelectableText::new(group, seg, SharedString::from(text.to_owned()))
                .with_highlights(styles)
                .links(links),
        )
        .into_any_element()
}

/// Tones found inside one flattened inline (commands in code spans, paths, diff statistics), the
/// `selachi-file:` links of the paths, and the inline code spans that are paths (for the tinted
/// chip and the attenuated `:line` suffix).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Enrich {
    pub tones: Vec<(Range<usize>, Tone)>,
    pub files: Vec<(Range<usize>, String)>,
    pub paths: Vec<crate::paths::FlatPath>,
}

/// What colours a message: shell commands (inline code that reads as one) by token, file paths
/// (`src/x.ts:12`, clickable) and `+N -N` statistics. Markdown links are left alone. (Tests only:
/// the render path always has a cwd and the existence cache.)
#[cfg(test)]
pub fn enrich(flat: &FlatInline) -> Enrich {
    enrich_with(flat, None, None)
}

fn enrich_with(flat: &FlatInline, cwd: Option<&Path>, cache: Option<&PathCache>) -> Enrich {
    let mut out = Enrich::default();
    let text = &flat.text;
    let code: Vec<Range<usize>> = flat
        .runs
        .iter()
        .filter(|(_, s)| s.code && !s.link)
        .map(|(r, _)| r.clone())
        .collect();
    let mut taken: Vec<Range<usize>> = flat.links.iter().map(|(r, _)| r.clone()).collect();
    for r in &code {
        let t = &text[r.clone()];
        if tint::looks_like_command(t) {
            for (rr, tone) in tint::tokenize_command(t) {
                let abs = r.start + rr.start..r.start + rr.end;
                if tone == Tone::Path {
                    add_paths(&text[abs.clone()], abs.start, &mut out, cwd, cache);
                }
                out.tones.push((abs, tone));
            }
        } else if let Some(p) = flat.paths.iter().find(|p| p.range == *r) {
            // The whole span is a path: accent chip, attenuated suffix, clickable.
            out.tones.push((r.clone(), Tone::Path));
            out.files.push((r.clone(), inline_file_url(p, cwd)));
            out.paths.push(p.clone());
        } else {
            add_paths(t, r.start, &mut out, cwd, cache);
        }
        taken.push(r.clone());
    }
    // prose: everything that is neither code nor a link
    taken.sort_by_key(|r| r.start);
    let mut at = 0;
    let mut gaps = Vec::new();
    for r in &taken {
        if r.start > at {
            gaps.push(at..r.start);
        }
        at = at.max(r.end);
    }
    if at < text.len() {
        gaps.push(at..text.len());
    }
    for g in gaps {
        let t = &text[g.clone()];
        add_paths(t, g.start, &mut out, cwd, cache);
        for (rr, tone) in tint::find_diffstat(t) {
            out.tones.push((g.start + rr.start..g.start + rr.end, tone));
        }
    }
    out.tones.sort_by_key(|(r, _)| r.start);
    // overlapping tones (a path found twice): the first wins
    let mut end = 0;
    out.tones.retain(|(r, _)| {
        let keep = r.start >= end;
        if keep {
            end = r.end;
        }
        keep
    });
    out.files.sort_by_key(|(r, _)| r.start);
    out
}

fn add_paths(
    t: &str,
    base: usize,
    out: &mut Enrich,
    cwd: Option<&Path>,
    cache: Option<&PathCache>,
) {
    for (r, url) in file_links(t, cwd, cache) {
        let r = base + r.start..base + r.end;
        if !out
            .tones
            .iter()
            .any(|(x, tn)| *tn == Tone::Path && x.start == r.start)
        {
            out.tones.push((r.clone(), Tone::Path));
        }
        out.files.push((r, url));
    }
}

/// `selachi-file:` URL of a path found in inline code, relative ones resolved against `cwd` (the
/// same base the other path links use). Unlike [`file_links`] the existence cache is not consulted:
/// the assistant's mention is painted and clickable even before the file exists.
fn inline_file_url(p: &crate::paths::FlatPath, cwd: Option<&Path>) -> String {
    let raw = Path::new(&p.path);
    let path = match cwd {
        Some(cwd) if !raw.is_absolute() => cwd.join(raw),
        _ => raw.to_path_buf(),
    };
    file_url(&path, p.line, p.col)
}

/// Color of a tone (the theme's palette; paths use the link accent).
pub fn tone_color(tone: Tone, theme: &Theme) -> Rgba {
    match tone {
        Tone::Path => theme.colors.accent,
        Tone::Added => theme.colors.success,
        Tone::Removed => theme.colors.error,
        _ => color_for(tone_kind(tone), theme).unwrap_or(theme.colors.text),
    }
}

/// A command line (the "Ran" rows) coloured by token.
pub fn command_text(cmd: &str, theme: &Theme) -> StyledText {
    let hl = tint::tokenize_command(cmd)
        .into_iter()
        .map(|(r, t)| {
            (
                r,
                HighlightStyle {
                    color: Some(tone_color(t, theme).into()),
                    ..HighlightStyle::default()
                },
            )
        })
        .collect::<Vec<_>>();
    StyledText::new(SharedString::from(cmd.to_string())).with_highlights(hl)
}

/// Highlights and `selachi-file:` links of an output.
pub type OutputTint = (
    Vec<(Range<usize>, HighlightStyle)>,
    Vec<(Range<usize>, String)>,
);

/// Tones and clickable file links of a command's output (paths with lines, `+N -N`). Tests only;
/// the render path passes the cwd and the existence cache through [`output_tint_in`].
#[cfg(test)]
pub fn output_tint(text: &str, theme: &Theme) -> OutputTint {
    output_tint_in(text, theme, None, None)
}

/// [`output_tint`] with relative paths resolved against `cwd` and existence checked through
/// `cache`.
pub fn output_tint_in(
    text: &str,
    theme: &Theme,
    cwd: Option<&Path>,
    cache: Option<&PathCache>,
) -> OutputTint {
    const MAX: usize = 64 * 1024;
    let head = &text[..text.floor_char_boundary(text.len().min(MAX))];
    let mut spans: Vec<(Range<usize>, Tone)> = tint::find_diffstat(head);
    let mut links = Vec::new();
    for (r, url) in file_links(head, cwd, cache) {
        spans.push((r.clone(), Tone::Path));
        links.push((r, url));
    }
    spans.sort_by_key(|(r, _)| r.start);
    let mut end = 0;
    spans.retain(|(r, _)| {
        let keep = r.start >= end;
        if keep {
            end = r.end;
        }
        keep
    });
    links.retain(|(r, _)| spans.iter().any(|(x, t)| *t == Tone::Path && x == r));
    let hl = spans
        .into_iter()
        .map(|(r, t)| {
            let mut h = HighlightStyle {
                color: Some(tone_color(t, theme).into()),
                ..HighlightStyle::default()
            };
            if t == Tone::Path {
                h.underline = Some(gpui::UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(theme.colors.accent.into()),
                    wavy: false,
                });
            }
            (r, h)
        })
        .collect();
    (hl, links)
}

/// One stretch of an inline with a single look.
#[derive(Clone, Debug)]
struct Seg {
    range: Range<usize>,
    style: InlineStyle,
    tone: Option<Tone>,
    file: bool,
    /// The stretch is an inline-code path (`crate::paths`).
    path: bool,
    /// The stretch is the `:line[:col]` suffix of an inline-code path.
    suffix: bool,
    /// The stretch falls inside a find-bar match.
    hl: bool,
}

/// Splits the text where the markdown style, a tone, a file link or a path (and its suffix)
/// changes.
fn segments(flat: &FlatInline, en: &Enrich, highlights: &[Range<usize>]) -> Vec<Seg> {
    let mut cuts = vec![0, flat.text.len()];
    for (r, _) in &flat.runs {
        cuts.extend([r.start, r.end]);
    }
    for (r, _) in &en.tones {
        cuts.extend([r.start, r.end]);
    }
    for (r, _) in &en.files {
        cuts.extend([r.start, r.end]);
    }
    for p in &en.paths {
        cuts.extend([p.range.start, p.range.end]);
        if let Some(s) = &p.suffix {
            cuts.extend([s.start, s.end]);
        }
    }
    for r in highlights {
        cuts.extend([r.start, r.end]);
    }
    cuts.sort_unstable();
    cuts.dedup();
    cuts.windows(2)
        .filter(|w| w[0] < w[1])
        .map(|w| {
            let r = w[0]..w[1];
            let style = flat
                .runs
                .iter()
                .filter(|(x, _)| x.start <= r.start && r.end <= x.end)
                .fold(InlineStyle::default(), |a, (_, s)| InlineStyle {
                    bold: a.bold || s.bold,
                    italic: a.italic || s.italic,
                    strike: a.strike || s.strike,
                    code: a.code || s.code,
                    link: a.link || s.link,
                });
            let tone = en
                .tones
                .iter()
                .find(|(x, _)| x.start <= r.start && r.end <= x.end)
                .map(|(_, t)| *t);
            let file = en
                .files
                .iter()
                .any(|(x, _)| x.start <= r.start && r.end <= x.end);
            let path = en
                .paths
                .iter()
                .any(|p| p.range.start <= r.start && r.end <= p.range.end);
            let suffix = en.paths.iter().any(|p| {
                p.suffix
                    .as_ref()
                    .is_some_and(|s| s.start <= r.start && r.end <= s.end)
            });
            let hl = highlights
                .iter()
                .any(|h| h.start <= r.start && r.end <= h.end);
            Seg {
                range: r,
                style,
                tone,
                file,
                path,
                suffix,
                hl,
            }
        })
        .collect()
}

/// Chip background of an inline-code path: the accent token, heavily faded (never a raw hex).
fn accent_chip(accent: Rgba) -> Rgba {
    Rgba { a: 0.14, ..accent }
}

fn inline_styles(
    flat: &FlatInline,
    en: &Enrich,
    theme: &Theme,
    highlights: &[Range<usize>],
) -> Vec<(Range<usize>, HighlightStyle)> {
    let c = theme.colors;
    segments(flat, en, highlights)
        .into_iter()
        .filter(|g| !g.style.is_plain() || g.tone.is_some() || g.hl)
        .map(|g| {
            let s = g.style;
            let mut h = HighlightStyle::default();
            if s.bold {
                h.font_weight = Some(FontWeight::SEMIBOLD);
            }
            if s.italic {
                h.font_style = Some(FontStyle::Italic);
            }
            if s.strike {
                h.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(c.muted.into()),
                });
            }
            if s.code {
                // Neutral, never the ANSI red (it read as an error): text on a tonal chip.
                h.background_color = Some(c.surface_2.into());
                h.color = Some(c.text.into());
            }
            if let Some(t) = g.tone {
                h.color = Some(tone_color(t, theme).into());
            }
            if g.path {
                // Accent chip (the token faded, never a literal hex) and an underline that marks
                // it as the link it is; the suffix keeps the chip but fades to muted.
                h.background_color = Some(accent_chip(c.accent).into());
                h.color = Some(c.accent.into());
                h.underline = Some(gpui::UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(c.accent.into()),
                    wavy: false,
                });
            }
            if s.link || g.file {
                h.color = Some(c.accent.into());
                h.underline = Some(gpui::UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(c.accent.into()),
                    wavy: false,
                });
            }
            if g.suffix {
                h.color = Some(c.muted.into());
            }
            if g.hl {
                h.background_color = Some(crate::find_bar::tint(theme).into());
            }
            (g.range, h)
        })
        .collect()
}

/// Runs for text that contains inline code: `HighlightStyle` cannot switch the font family, so
/// every span gets a full `TextRun` (UI font for prose, mono for code). `weight` / `color` are the
/// block's own, since runs replace the parent's text style.
fn code_runs(
    flat: &FlatInline,
    en: &Enrich,
    theme: &Theme,
    weight: FontWeight,
    color: Rgba,
    highlights: &[Range<usize>],
) -> Vec<TextRun> {
    let c = theme.colors;
    segments(flat, en, highlights)
        .into_iter()
        .map(|g| {
            let s = g.style;
            let mut f = gpui::font(if s.code {
                theme.typography.mono_family
            } else {
                theme.typography.ui_family
            });
            f.weight = if s.bold { FontWeight::SEMIBOLD } else { weight };
            if s.italic {
                f.style = FontStyle::Italic;
            }
            let (mut fg, mut bg) = match (s.code, s.link) {
                (_, true) => (c.accent, None),
                (true, false) => (c.text, Some(c.surface_2)),
                (false, false) => (color, None),
            };
            if let Some(t) = g.tone {
                fg = tone_color(t, theme);
            }
            if g.path {
                // Accent chip and text, like the highlight path; the suffix fades to muted.
                fg = c.accent;
                bg = Some(accent_chip(c.accent));
            }
            if g.file || s.link {
                fg = c.accent;
            }
            if g.suffix {
                fg = c.muted;
            }
            if g.hl {
                bg = Some(crate::find_bar::tint(theme));
            }
            let linky = s.link || g.file || g.path;
            TextRun {
                len: g.range.len(),
                font: f,
                color: fg.into(),
                background_color: bg.map(Into::into),
                underline: linky.then(|| gpui::UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(c.accent.into()),
                    wavy: false,
                }),
                strikethrough: s.strike.then(|| StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(c.muted.into()),
                }),
            }
        })
        .collect()
}

fn inline_el(
    inlines: &[MdInline],
    r: &MdRender<'_>,
    weight: FontWeight,
    color: Rgba,
) -> AnyElement {
    let mut flat = flatten(inlines);
    let en = enrich_with(&flat, r.cwd.as_deref(), r.cache.as_deref());
    let hl_ranges = r
        .highlight
        .as_ref()
        .map(|h| h.ranges(&flat.text))
        .unwrap_or_default();
    let has_code = flat.runs.iter().any(|(_, s)| s.code);
    // Paths are clickable like links; the group's `on_link` hook routes `selachi-file:`.
    flat.links
        .extend(en.files.iter().map(|(r, u)| (r.clone(), u.clone())));
    flat.links.sort_by_key(|(r, _)| r.start);
    if let (Some(group), Some(seg)) = (&r.group, r.seg(&flat.text)) {
        let sel = SelectableText::new(group, seg, SharedString::from(flat.text.clone()));
        let sel = if has_code {
            sel.with_runs(code_runs(&flat, &en, &r.theme, weight, color, &hl_ranges))
        } else {
            sel.with_highlights(inline_styles(&flat, &en, &r.theme, &hl_ranges))
        };
        return sel.links(flat.links).into_any_element();
    }
    let text = if has_code {
        let runs = code_runs(&flat, &en, &r.theme, weight, color, &hl_ranges);
        StyledText::new(SharedString::from(flat.text)).with_runs(runs)
    } else {
        let styles = inline_styles(&flat, &en, &r.theme, &hl_ranges);
        StyledText::new(SharedString::from(flat.text)).with_highlights(styles)
    };
    if flat.links.is_empty() {
        return text.into_any_element();
    }
    let (ranges, urls): (Vec<_>, Vec<_>) = flat.links.into_iter().unzip();
    InteractiveText::new(r.id("md-text"), text)
        .on_click(ranges, move |ix, _, cx| {
            if let Some(url) = urls.get(ix).filter(|u| is_openable(u)) {
                cx.open_url(url);
            }
        })
        .into_any_element()
}

fn heading_size(level: u8) -> f32 {
    match level {
        1 => 22.0,
        2 => 19.0,
        3 => 16.5,
        _ => 15.0,
    }
}

const BODY_SIZE: f32 = 14.5;

fn render_block(block: &MdBlock, r: &MdRender<'_>) -> AnyElement {
    let ty = r.theme.typography;
    let theme = r.theme;
    let c = theme.colors;
    r.block_start();
    match block {
        MdBlock::Heading { level, inlines } => div()
            .w_full()
            .min_w_0()
            .mt(px(if *level <= 2 { 16.0 } else { 10.0 }))
            .mb(px(4.0))
            .text_size(px(heading_size(*level)))
            .font_weight(if *level <= 3 {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .line_height(relative(1.35))
            .text_color(c.text)
            .child(inline_el(
                inlines,
                r,
                if *level <= 3 {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                },
                c.text,
            ))
            .into_any_element(),
        MdBlock::Paragraph(inlines) => div()
            .w_full()
            .min_w_0()
            .my(px(if r.in_list.get() { 1.0 } else { 4.0 }))
            .text_size(px(BODY_SIZE))
            .line_height(relative(1.6))
            .text_color(c.text)
            .child(inline_el(inlines, r, FontWeight::NORMAL, c.text))
            .into_any_element(),
        MdBlock::CodeBlock { lang, text } => code_block(lang.as_deref(), text, r),
        MdBlock::List {
            ordered,
            start,
            items,
        } => {
            let rows: Vec<AnyElement> = items
                .iter()
                .enumerate()
                .map(|(i, item)| list_item(*ordered, *start + i as u64, item, r))
                .collect();
            div()
                .w_full()
                .min_w_0()
                .my(px(4.0))
                .flex()
                .flex_col()
                .gap(px(1.0))
                .children(rows)
                .into_any_element()
        }
        MdBlock::Quote(inner) => div()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .my(px(6.0))
            .px(px(14.0))
            .py(px(4.0))
            .rounded(px(Radius::SM))
            .bg(c.surface_1)
            .text_color(c.muted)
            .flex()
            .flex_col()
            .children(inner.iter().map(|b| render_block(b, r)))
            .into_any_element(),
        MdBlock::Rule => div()
            .my(px(14.0))
            .flex()
            .flex_row()
            .gap(px(6.0))
            .children((0..3).map(|i| {
                div()
                    .size(px(4.0))
                    .bg(if i == 1 { c.outline } else { c.surface_4 })
            }))
            .into_any_element(),
        MdBlock::Table(t) => table(t, r),
        MdBlock::Image { alt, .. } => div()
            .w_full()
            .min_w_0()
            .my(px(4.0))
            .text_size(px(ty.ui_size_md))
            .text_color(c.outline)
            .child(SharedString::from(format!("[imagen: {alt}]")))
            .into_any_element(),
        MdBlock::Html(h) => div()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .my(px(4.0))
            .font_family(theme.typography.mono_family)
            .text_size(px(ty.ui_size_sm))
            .text_color(c.outline)
            .child(SharedString::from(h.trim_end().to_owned()))
            .into_any_element(),
    }
}

fn code_block(lang: Option<&str>, text: &str, r: &MdRender<'_>) -> AnyElement {
    let ty = r.theme.typography;
    let theme = r.theme;
    let c = theme.colors;
    let ordinal = r.next_code.get();
    r.next_code.set(ordinal + 1);
    let hl = r.parsed.code.get(ordinal);
    let body = text.trim_end_matches('\n');
    let lines: Vec<AnyElement> = body
        .split('\n')
        .enumerate()
        .map(|(i, line)| {
            let spans: &[(Range<usize>, HighlightKind)] =
                hl.and_then(|h| h.lines.get(i)).map_or(&[], Vec::as_slice);
            let styled: Vec<(Range<usize>, HighlightStyle)> = spans
                .iter()
                .filter(|(range, _)| {
                    range.end <= line.len()
                        && line.is_char_boundary(range.start)
                        && line.is_char_boundary(range.end)
                })
                .map(|(range, kind)| {
                    (
                        range.clone(),
                        HighlightStyle {
                            color: color_for(*kind, &theme).map(Into::into),
                            font_style: (*kind == HighlightKind::Comment)
                                .then_some(FontStyle::Italic),
                            ..HighlightStyle::default()
                        },
                    )
                })
                .collect();
            let text_el: AnyElement = match (&r.group, r.seg(line)) {
                (Some(group), Some(seg)) => {
                    SelectableText::new(group, seg, SharedString::from(line.to_owned()))
                        .with_highlights(styled)
                        .into_any_element()
                }
                _ => StyledText::new(SharedString::from(line.to_owned()))
                    .with_highlights(styled)
                    .into_any_element(),
            };
            div()
                .min_h(px(19.0))
                .whitespace_nowrap()
                .child(text_el)
                .into_any_element()
        })
        .collect();
    // A command block can run in a terminal tab. Prompts are dropped, so a `$ cargo test` copied
    // from a transcript runs as `cargo test`.
    let run_btn = match (&r.run, hl) {
        (Some(run), Some(h)) if h.runnable => {
            let run = run.clone();
            let cmd: String = body
                .lines()
                .map(tint::without_prompt)
                .collect::<Vec<_>>()
                .join("\n");
            Some(
                div()
                    .id(r.id("md-run"))
                    .occlude()
                    .flex_none()
                    .h(px(22.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .rounded(px(Radius::CONTROL))
                    .cursor_pointer()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .hover(move |s| s.bg(c.surface_3).text_color(c.text))
                    .tooltip(ui_kit::Tooltip::text(
                        &theme,
                        "Abrir una terminal en la carpeta del hilo y escribir el comando",
                    ))
                    .child(icon(Icon::Terminal, 12.0, c.muted))
                    .child("Ejecutar")
                    .on_click(move |_, window, cx| run(cmd.as_str(), window, cx))
                    .into_any_element(),
            )
        }
        _ => None,
    };
    let copy_text = body.to_string();
    let copy_group = r.group.clone();
    let dronte_btn = dronte_sql_block(lang).then(|| {
        let sql = body.to_string();
        let root = r.cwd.clone();
        let enabled = r.dronte_present;
        let mut btn = div()
            .id(r.id("md-dronte"))
            .debug_selector(|| "md-dronte".to_string())
            .occlude()
            .flex_none()
            .h(px(22.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .rounded(px(Radius::CONTROL))
            .text_size(px(ty.ui_size_xs));
        if enabled {
            btn = btn
                .cursor_pointer()
                .text_color(c.muted)
                .hover(move |s| s.bg(c.surface_3).text_color(c.text))
                .tooltip(ui_kit::Tooltip::text(
                    &theme,
                    "Abrir este SQL en Dronte (sin ejecutarlo)",
                ))
                .on_click(move |_, _window, cx: &mut App| {
                    if let Some(bus) = cx.try_global::<crate::hub::ChatEventBus>().cloned() {
                        bus.emit(
                            crate::hub::ChatEvent::OpenInDronte {
                                sql: sql.clone(),
                                root: root.clone(),
                            },
                            cx,
                        );
                    }
                })
                .child(icon(Icon::Grid, 12.0, c.muted))
                .child("Abrir en Dronte");
        } else {
            // Disabled without Dronte: greyed out, no click, and it says why on hover.
            btn = btn
                .text_color(c.outline)
                .tooltip(ui_kit::Tooltip::text(&theme, "Abre Dronte para usar esto"))
                .child(icon(Icon::Grid, 12.0, c.outline))
                .child("Abrir en Dronte");
        }
        btn.into_any_element()
    });
    let api_btn = r
        .run
        .as_ref()
        .and_then(|_| api_block_kind(lang, body))
        .map(|kind| {
            let text = body.to_string();
            div()
                .id(r.id("md-api"))
                .occlude()
                .flex_none()
                .h(px(22.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .gap(px(4.0))
                .rounded(px(Radius::CONTROL))
                .cursor_pointer()
                .text_size(px(ty.ui_size_xs))
                .text_color(c.muted)
                .hover(move |s| s.bg(c.surface_3).text_color(c.text))
                .tooltip(ui_kit::Tooltip::text(
                    &theme,
                    "Cargar la petición en el panel API (sin enviarla)",
                ))
                .child(icon(Icon::Link, 12.0, c.muted))
                .child("Probar en API")
                .on_click(move |_, _window, cx: &mut App| {
                    if let Some(bus) = cx.try_global::<crate::hub::ChatEventBus>().cloned() {
                        bus.emit(
                            crate::hub::ChatEvent::OpenInApi {
                                text: text.clone(),
                                kind,
                            },
                            cx,
                        );
                    }
                })
                .into_any_element()
        });
    // The block's "⋯" menu: «Crear tarea con esta query» for SQL and «Comprobar contra la base
    // (Dronte)» for code blocks that declare a struct/class.
    let mut menu_items: Vec<MenuItem> = Vec::new();
    if dronte_sql_block(lang) {
        let sql = body.to_string();
        let root = r.cwd.clone();
        menu_items.push(
            MenuItem::action("code-task", "Crear tarea con esta query")
                .icon(Icon::Task)
                .on_select(move |_, cx| {
                    if let Some(bus) = cx.try_global::<crate::hub::ChatEventBus>().cloned() {
                        bus.emit(
                            crate::hub::ChatEvent::CreateTaskWithQuery {
                                sql: sql.clone(),
                                root: root.clone(),
                            },
                            cx,
                        );
                    }
                }),
        );
    }
    if let Some(language) = crate::dronte::entity_block_language(lang, body) {
        let code = body.to_string();
        let root = r.cwd.clone();
        menu_items.push(
            MenuItem::action("code-entity", "Comprobar contra la base (Dronte)")
                .icon(Icon::Grid)
                .on_select(move |_, cx| {
                    if let Some(bus) = cx.try_global::<crate::hub::ChatEventBus>().cloned() {
                        bus.emit(
                            crate::hub::ChatEvent::CheckEntity {
                                code: code.clone(),
                                language: language.to_string(),
                                root: root.clone(),
                            },
                            cx,
                        );
                    }
                }),
        );
    }
    let code_menu = (!menu_items.is_empty()).then(|| {
        let handle = code_menu_handle(r.id_base, ordinal);
        let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
        let track = bounds.clone();
        let click_handle = handle.clone();
        let button = div()
            .relative()
            .flex_none()
            .child(
                div()
                    .id(r.id("md-more-btn"))
                    .debug_selector(|| "md-more".to_string())
                    .occlude()
                    .size(px(22.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(Radius::CONTROL))
                    .cursor_pointer()
                    .text_color(c.muted)
                    .hover(move |s| s.bg(c.surface_3).text_color(c.text))
                    .tooltip(ui_kit::Tooltip::text(&theme, "Más acciones"))
                    .child(icon(Icon::Dots, 12.0, c.muted))
                    .on_click(move |_, window, _| {
                        if let Some(b) = bounds.get() {
                            click_handle.toggle_below(b, window);
                        }
                    }),
            )
            .child(
                canvas(move |b, _, _| track.set(Some(b)), |_, (), _, _| {})
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
            );
        ContextMenu::new(format!("md-more-ctx-{}-{ordinal}", r.id_base), &theme)
            .handle(&handle)
            .items(menu_items)
            .target(button)
            .into_any_element()
    });
    let copy = div()
        .id(r.id("md-copy"))
        .occlude()
        .flex_none()
        .h(px(22.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .rounded(px(Radius::CONTROL))
        .cursor_pointer()
        .text_size(px(ty.ui_size_xs))
        .text_color(c.muted)
        .hover(move |s| s.bg(c.surface_3).text_color(c.text))
        .tooltip(ui_kit::Tooltip::text(&theme, "Copiar código"))
        .child(icon(Icon::Copy, 12.0, c.muted))
        .child("Copiar")
        .on_click(move |_, window, cx| match &copy_group {
            Some(g) => g.copy_text(copy_text.clone(), window, cx),
            None => cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone())),
        });
    let sql_dot: Option<AnyElement> =
        if r.dronte_present && dronte_sql_block(lang) && !body.trim().is_empty() {
            match crate::dronte_sql::cached_sql(body) {
                Some(crate::dronte_sql::SqlCheck::Ready(status, issues)) => {
                    let color = match status {
                        crate::dronte::SqlStatus::Ok => Some(c.success),
                        crate::dronte::SqlStatus::Warning => Some(c.warning),
                        crate::dronte::SqlStatus::Error => Some(c.error),
                        crate::dronte::SqlStatus::Unknown => None,
                    };
                    color.map(|color| {
                        let hash = crate::dronte_sql::sql_hash(body);
                        let mut dot = div()
                            .id(r.id("md-sql-dot"))
                            .debug_selector(move || format!("sql-dot-{hash:x}"))
                            .flex_none()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(color);
                        if let Some(tip) = crate::dronte_sql::validation_tip(status, &issues) {
                            dot = dot.tooltip(ui_kit::Tooltip::text(&theme, tip));
                        }
                        dot.into_any_element()
                    })
                }
                _ => None,
            }
        } else {
            None
        };
    div()
        .w_full()
        .min_w_0()
        .my(px(6.0))
        .rounded(px(Radius::SM))
        .bg(c.surface_1)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .min_w_0()
                .h(px(28.0))
                .px(px(14.0))
                .pr(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .children(sql_dot)
                        .child(
                            div()
                                .text_size(px(ty.ui_size_xs))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c.outline)
                                .child(SharedString::from(
                                    lang.filter(|l| !l.is_empty()).unwrap_or("texto").to_owned(),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(2.0))
                        .children(api_btn)
                        .children(dronte_btn)
                        .children(run_btn)
                        .children(code_menu)
                        .child(copy),
                ),
        )
        .child(
            div()
                .id(r.id("md-code-scroll"))
                .w_full()
                .min_w_0()
                .px(px(14.0))
                .pb(px(12.0))
                .overflow_x_scroll()
                .font_family(theme.typography.mono_family)
                .text_size(px(12.5))
                .text_color(c.text)
                .flex()
                .flex_col()
                .children(lines),
        )
        .into_any_element()
}

fn list_item(ordered: bool, number: u64, item: &MdListItem, r: &MdRender<'_>) -> AnyElement {
    let c = r.theme.colors;
    let marker: AnyElement = match item.checked {
        Some(done) => div()
            .mt(px(4.0))
            .size(px(16.0))
            .flex_none()
            .rounded(px(5.0))
            .bg(c.surface_3)
            .flex()
            .items_center()
            .justify_center()
            .when(done, |d| d.child(icon(Icon::Check, 12.0, c.text)))
            .into_any_element(),
        None if ordered => div()
            .flex_none()
            .w(px(22.0))
            .text_size(px(BODY_SIZE))
            .line_height(relative(1.6))
            .text_color(c.muted)
            .child(SharedString::from(format!("{number}.")))
            .into_any_element(),
        None => div()
            .flex_none()
            .w(px(22.0))
            .pt(px(11.0))
            .child(div().size(px(5.0)).rounded_full().bg(c.outline))
            .into_any_element(),
    };
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .gap(px(8.0))
        .pl(px(4.0))
        .child(marker)
        .child({
            let was = r.in_list.replace(true);
            let body = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .children(item.blocks.iter().map(|b| render_block(b, r)));
            r.in_list.set(was);
            body
        })
        .into_any_element()
}

fn table(t: &MdTable, r: &MdRender<'_>) -> AnyElement {
    use crate::md_table_resize::{self as resize, TableKey};
    let c = r.theme.colors;
    let key = TableKey {
        row: r.id_base,
        table: {
            let i = r.next_table.get();
            r.next_table.set(i + 1);
            i
        },
    };
    let n = t
        .header
        .len()
        .max(t.rows.iter().map(Vec::len).max().unwrap_or(0));
    // Widths the user dragged (fractions of the table); none = equal flexible columns.
    let fractions = resize::fractions(key, n);
    // Table width of the last layout, read when a border drag starts.
    let table_w = Rc::new(Cell::new(0.0f32));
    let cell = |inlines: &[MdInline],
                align: MdAlign,
                header: bool,
                row: usize,
                col: usize|
     -> AnyElement {
        // Cells of a row are tab separated, rows are lines.
        if col > 0 {
            r.gap.set(Gap::Tab);
        } else if row > 0 {
            r.gap.set(Gap::Line);
        }
        let d = div().min_w_0().overflow_hidden();
        let d = match fractions.as_ref().and_then(|f| f.get(col)) {
            Some(&f) => d.flex_none().w(relative(f)),
            None => d.flex_1(),
        };
        let d = d
            .px(px(12.0))
            .py(px(7.0))
            .flex()
            .text_size(px(13.5))
            .when(header, |d| d.font_weight(FontWeight::MEDIUM))
            .text_color(if header { c.text } else { c.muted });
        let d = match align {
            MdAlign::Right => d.justify_end(),
            MdAlign::Center => d.justify_center(),
            _ => d,
        };
        let (weight, color) = if header {
            (FontWeight::MEDIUM, c.text)
        } else {
            (FontWeight::NORMAL, c.muted)
        };
        let d = d.child(inline_el(inlines, r, weight, color));
        if !header || col + 1 >= n {
            return d.into_any_element();
        }
        // Border handle between this header cell and the next one.
        let width = table_w.clone();
        let handle = div()
            .id(r.id("md-th-resize"))
            .debug_selector(move || format!("md-table-resize-{}-{col}", key.table))
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(6.0))
            .cursor(gpui::CursorStyle::ResizeLeftRight)
            .hover(move |s| s.bg(c.outline_soft))
            .tooltip(ui_kit::Tooltip::text(
                &r.theme,
                "Arrastra para cambiar el ancho · doble clic: anchos iguales",
            ))
            .on_mouse_down(gpui::MouseButton::Left, move |e, window, cx| {
                if e.click_count >= 2 {
                    resize::end_drag();
                    resize::reset(key);
                } else {
                    resize::start_drag(key, col, f32::from(e.position.x), width.get(), n);
                }
                cx.stop_propagation();
                window.refresh();
            });
        d.relative().child(handle).into_any_element()
    };
    let align = |i: usize| t.aligns.get(i).copied().unwrap_or(MdAlign::None);
    let header = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .bg(c.surface_2)
        .children(
            t.header
                .iter()
                .enumerate()
                .map(|(i, h)| cell(h, align(i), true, 0, i)),
        );
    let rows = t.rows.iter().enumerate().map(|(ri, row)| {
        div().w_full().min_w_0().flex().flex_row().children(
            row.iter()
                .enumerate()
                .map(|(i, h)| cell(h, align(i), false, ri + 1, i)),
        )
    });
    let measured = table_w.clone();
    let tracker = canvas(
        move |bounds: Bounds<Pixels>, _window, _cx| measured.set(f32::from(bounds.size.width)),
        move |_bounds, (), window, _cx| {
            // Listen to the mouse only while one of this table's borders is dragged.
            if !resize::is_dragging(key) {
                return;
            }
            window.on_mouse_event(move |e: &gpui::MouseMoveEvent, phase, window, _cx| {
                if phase == gpui::DispatchPhase::Bubble && resize::drag_to(f32::from(e.position.x))
                {
                    window.refresh();
                }
            });
            window.on_mouse_event(move |_: &gpui::MouseUpEvent, phase, window, _cx| {
                if phase == gpui::DispatchPhase::Bubble && resize::end_drag() {
                    window.refresh();
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();
    div()
        .relative()
        .w_full()
        .min_w_0()
        .my(px(6.0))
        .rounded(px(Radius::SM))
        .bg(c.surface_1)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(header)
        .children(rows)
        .child(tracker)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use MdInline::{Code, Emph, Link, SoftBreak, Strong, Text};

    #[test]
    fn code_blocks_are_numbered_in_document_order() {
        let md = "```rust\nfn a() {}\n```\n\ntext\n\n- item\n\n  ```json\n  {}\n  ```\n\n> ```toml\n> a = 1\n> ```\n";
        let found = code_blocks(&markdown_blocks(md));
        let langs: Vec<_> = found.iter().map(|(i, l, _)| (*i, l.as_str())).collect();
        assert_eq!(langs, vec![(0, "rust"), (1, "json"), (2, "toml")]);
        let parsed = parse_markdown(md);
        assert_eq!(parsed.code.len(), 3);
    }

    #[test]
    fn body_parses_once_and_streaming_fences_survive() {
        let b = MdBody::new("Hola\n\n```json\n{\"a\": 1".to_string());
        let n = b.parsed().blocks.len();
        assert_eq!(n, 2, "paragraph + an unclosed fence");
        assert!(std::ptr::eq(b.parsed(), b.parsed()));
        assert_eq!(b.text().len(), 21);
    }

    #[test]
    fn styles_nest_and_links_collect() {
        let f = flatten(&[
            Text("a ".into()),
            Strong(vec![Text("b ".into()), Emph(vec![Text("c".into())])]),
            Code("d".into()),
        ]);
        assert_eq!(f.text, "a b cd");
        assert_eq!(f.runs.len(), 3);
        assert!(f.runs.windows(2).all(|w| w[0].0.end <= w[1].0.start));
        let f = flatten(&[
            Text("ver ".into()),
            Link {
                url: "https://x.dev".into(),
                children: vec![Text("docs".into())],
            },
            SoftBreak,
        ]);
        assert_eq!(f.text, "ver docs ");
        assert_eq!(f.links, vec![(4..8, "https://x.dev".to_string())]);
    }

    #[test]
    fn element_ids_of_two_rows_never_collide() {
        // The old `id_base * 997 + i` gave (base 1, i = 997) the same id as (base 2, i = 0).
        let parsed = parse_markdown("x");
        let (a, b) = (
            MdRender::new(Theme::dark(), &parsed, 1),
            MdRender::new(Theme::dark(), &parsed, 2),
        );
        let ids_a: Vec<_> = (0..1500).map(|_| a.id("md-text")).collect();
        let ids_b: Vec<_> = (0..1500).map(|_| b.id("md-text")).collect();
        let all: std::collections::HashSet<_> = ids_a.iter().chain(ids_b.iter()).collect();
        assert_eq!(all.len(), 3000);
        assert_ne!(
            a.id("md-text"),
            a.id("md-copy"),
            "the ordinal advances for every kind"
        );
    }

    #[test]
    fn shell_blocks_are_coloured_and_command_only_blocks_are_runnable() {
        let parsed = parse_markdown(
            "```bash\n# build\ncargo build --release\nOutput here\n```\n\n\
             ```\nnpm test\n```\n\n```\nHola mundo\n```\n",
        );
        assert_eq!(parsed.code.len(), 3);
        let bash = &parsed.code[0];
        assert!(!bash.runnable, "an output line makes the block prose");
        assert_eq!(bash.lines[0], vec![(0..7, HighlightKind::Comment)]);
        assert_eq!(bash.lines[1][0], (0..5, HighlightKind::Function));
        assert_eq!(bash.lines[1][1], (6..11, HighlightKind::Type));
        assert!(bash.lines[2].is_empty());
        let cmd = &parsed.code[1];
        assert!(cmd.runnable);
        assert_eq!(cmd.lines[0][0], (0..3, HighlightKind::Function));
        let prose = &parsed.code[2];
        assert!(!prose.runnable);
        assert!(prose.lines.iter().all(Vec::is_empty));
    }

    #[test]
    fn only_web_links_open() {
        assert!(is_openable("https://selachi.dev"));
        assert!(is_openable("mailto:a@b.c"));
        assert!(!is_openable("docs/PLAN.md"));
        assert!(!is_openable("javascript:alert(1)"));
    }

    #[test]
    fn syntax_colors_never_use_the_accent() {
        for theme in [Theme::dark(), Theme::light()] {
            for kind in [
                HighlightKind::Keyword,
                HighlightKind::String,
                HighlightKind::Function,
                HighlightKind::Type,
            ] {
                assert_ne!(color_for(kind, &theme), Some(theme.colors.accent));
            }
            assert!(color_for(HighlightKind::Plain, &theme).is_none());
        }
    }

    #[test]
    fn commands_paths_and_diffstats_are_tinted_but_links_are_left_alone() {
        let parsed = parse_markdown(
            "Corre `cargo test -p ui_chat` y mira src/lib.rs:12 (+4 -1), luego [docs/a.md](https://x.dev) y `Foo`.",
        );
        let MdBlock::Paragraph(inl) = &parsed.blocks[0] else {
            panic!("{:?}", parsed.blocks)
        };
        let flat = flatten(inl);
        let en = enrich(&flat);
        let at = |t: Tone| -> Vec<&str> {
            en.tones
                .iter()
                .filter(|(_, x)| *x == t)
                .map(|(r, _)| &flat.text[r.clone()])
                .collect()
        };
        assert_eq!(at(Tone::Command), vec!["cargo"]);
        assert_eq!(at(Tone::Subcommand), vec!["test"]);
        assert_eq!(at(Tone::Flag), vec!["-p"]);
        assert_eq!(at(Tone::Path), vec!["src/lib.rs:12"]);
        assert_eq!(at(Tone::Added), vec!["+4"]);
        assert_eq!(at(Tone::Removed), vec!["-1"]);
        assert_eq!(en.files.len(), 1);
        assert_eq!(en.files[0].1, "selachi-file:src/lib.rs:12");
        // one look per stretch: the segments tile the text
        let segs = segments(&flat, &en, &[]);
        assert_eq!(segs.first().map(|s| s.range.start), Some(0));
        assert_eq!(segs.last().map(|s| s.range.end), Some(flat.text.len()));
        assert!(segs.windows(2).all(|w| w[0].range.end == w[1].range.start));
    }

    #[test]
    fn find_highlight_splits_and_marks_the_matching_spans() {
        let parsed = parse_markdown("uno dos uno");
        let MdBlock::Paragraph(inl) = &parsed.blocks[0] else {
            panic!("{:?}", parsed.blocks)
        };
        let flat = flatten(inl);
        let en = enrich(&flat);
        let hl = crate::find_bar::find_all(&flat.text, "uno", false);
        assert_eq!(hl.len(), 2);
        let segs = segments(&flat, &en, &hl);
        let marked: Vec<&str> = segs
            .iter()
            .filter(|s| s.hl)
            .map(|s| &flat.text[s.range.clone()])
            .collect();
        assert_eq!(marked, vec!["uno", "uno"]);
    }

    #[test]
    fn output_tint_links_paths_and_colours_stats() {
        let t = "error[E0308] at crates/a/src/x.rs:41:9
 2 files changed, +12 -3";
        let (hl, links) = output_tint(t, &Theme::dark());
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].1, "selachi-file:crates/a/src/x.rs:41:9");
        assert_eq!(hl.len(), 3, "the path and the two statistics");
    }

    #[test]
    fn flatten_marks_inline_code_that_is_a_path() {
        let f = flatten(&[
            Text("mira ".into()),
            Code("crates/ui_viewer/src/tree_panel.rs:3".into()),
            Text(" y ".into()),
            Code("respect_ignore: true".into()),
            Text(" y ".into()),
            Code(".env".into()),
        ]);
        // Only the two real paths are remembered; the field-like code stays plain.
        assert_eq!(f.paths.len(), 2, "{:?}", f.paths);
        let first = &f.paths[0];
        assert_eq!(
            &f.text[first.range.clone()],
            "crates/ui_viewer/src/tree_panel.rs:3"
        );
        assert_eq!(&f.text[first.suffix.clone().unwrap()], ":3");
        assert_eq!((first.line, first.col), (Some(3), None));
        assert_eq!(&f.text[f.paths[1].range.clone()], ".env");
        assert!(f.paths[1].suffix.is_none());
    }

    #[test]
    fn inline_code_paths_are_toned_and_linked_like_prose_paths() {
        let f = flatten(&[Text("ver ".into()), Code("integrations.rs:353".into())]);
        let en = enrich(&f);
        assert_eq!(en.paths.len(), 1);
        assert_eq!(en.files.len(), 1);
        assert_eq!(en.files[0].1, "selachi-file:integrations.rs:353");
        assert!(
            en.tones
                .iter()
                .any(|(r, t)| *t == Tone::Path && *r == en.paths[0].range)
        );
        // Plain inline code is left as it was: no path mark, no link.
        let f = flatten(&[Code("respect_ignore: true".into())]);
        let en = enrich(&f);
        assert!(en.paths.is_empty() && en.files.is_empty());
    }

    #[test]
    fn only_existing_paths_become_links_and_the_check_is_cached() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "fn a() {}\n").unwrap();
        let text = "mira src/a.rs:3:2, src/missing.rs, https://x.dev/a.rs y 1.2.3";
        let cache = PathCache::new();
        // First use checks the existing path once; the missing one stays unlinked.
        assert!(!cache.linkable(&dir.path().join("src").join("missing.rs")));
        let links = file_links(text, Some(dir.path()), Some(&cache));
        assert_eq!(links.len(), 1, "{links:?}");
        assert!(links[0].1.contains("a.rs:3:2"), "{}", links[0].1);
        // Second use reads the cache (same answer).
        assert_eq!(file_links(text, Some(dir.path()), Some(&cache)), links);
        assert!(links[0].1.starts_with("selachi-file:"));
        assert!(!links[0].1.contains("https://") && !links[0].1.contains("1.2.3"));
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;

    #[test]
    fn local_images_resolve_only_existing_relative_and_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        let rel = dir.path().join("shot.png");
        image::RgbaImage::new(4, 4).save(&rel).unwrap();
        let md = format!(
            "![a](shot.png)\n\n![b](missing.png)\n\n![c](https://example.com/x.png)\n\n![d]({})\n",
            rel.display().to_string().replace('\\', "/")
        );
        let found = local_images(&parse_markdown(&md), dir.path());
        assert_eq!(found, vec![rel]);
    }
}

#[cfg(test)]
mod api_tests {
    use super::*;
    use crate::hub::ApiRequestKind;

    #[test]
    fn http_and_rest_blocks_offer_the_api_action() {
        assert_eq!(
            api_block_kind(Some("http"), "GET https://x/health"),
            Some(ApiRequestKind::Http)
        );
        assert_eq!(
            api_block_kind(Some("REST"), "POST https://x/users"),
            Some(ApiRequestKind::Http)
        );
        assert_eq!(api_block_kind(Some("http"), "   "), None);
    }

    #[test]
    fn shell_blocks_offer_the_api_action_only_for_curl() {
        assert_eq!(
            api_block_kind(Some("bash"), "curl https://x/users"),
            Some(ApiRequestKind::Curl)
        );
        assert_eq!(
            api_block_kind(Some("sh"), "  curl -X POST https://x/users"),
            Some(ApiRequestKind::Curl)
        );
        assert_eq!(
            api_block_kind(Some("powershell"), "curl.exe https://x"),
            Some(ApiRequestKind::Curl)
        );
        assert_eq!(
            api_block_kind(Some("cmd"), "curl -H 'X: 1' https://x"),
            Some(ApiRequestKind::Curl)
        );
        assert_eq!(
            api_block_kind(None, "curl https://x/users"),
            Some(ApiRequestKind::Curl)
        );
    }

    #[test]
    fn other_blocks_do_not_offer_the_api_action() {
        assert_eq!(api_block_kind(Some("bash"), "ls -la"), None);
        assert_eq!(api_block_kind(Some("sh"), "echo curl https://x"), None);
        assert_eq!(api_block_kind(Some("curl"), "curl https://x"), None);
        assert_eq!(api_block_kind(Some("rust"), "curl https://x"), None);
        assert_eq!(api_block_kind(Some("bash"), "curl"), None);
    }
}
