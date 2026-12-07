//! Custom gpui element that paints the terminal grid.
//!
//! Per frame (in `prepaint`) it takes one [`term_core::Snapshot`] (into a reused buffer) and, for
//! every row, looks up a [`CachedRow`] by the row's content hash. Only rows whose content changed
//! are rebuilt:
//! * background runs, merged horizontally and only where the cell background differs from the
//!   terminal background,
//! * one shaped line per text segment of a row (colors/weights as `TextRun`s), with glyphs
//!   pinned to the cell grid via `force_width`; wide characters get their own segment.
//!
//! The cache is keyed by content, not by row index, so scrolling reuses the shaped lines of the
//! rows that merely moved. Rows not used in the last frame are evicted, so memory is bounded by
//! the viewport. `paint` replays cached rows plus the cursor quad (block, or hollow when the
//! window is unfocused), so a frame in which nothing changed shapes no text at all.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    App, BorderStyle, Bounds, ElementInputHandler, Entity, Font, FontStyle, FontWeight,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, PaintQuad, Pixels, ShapedLine,
    SharedString, StrikethroughStyle, Style, TextRun, UnderlineStyle, Window, fill, font, outline,
    point, px, relative, size,
};
use term_core::{
    BlockState, CellFlags, CellView, CommandInput, Rgb8, Snapshot, Tint, classify_command_tint,
    classify_tint,
};
use theme::TerminalColors;

use store::config::CursorStyle;

use crate::block_layout;
use crate::terminal_view::{TermSettings, TerminalView, hsla};

pub struct TerminalElement {
    view: Entity<TerminalView>,
}

impl TerminalElement {
    pub fn new(view: Entity<TerminalView>) -> Self {
        Self { view }
    }
}

/// Distance from the grid's left edge to the gutter marker, and its width.
const GUTTER_X: f32 = 6.0;
const GUTTER_W: f32 = 2.0;
/// Cache key space of fold-summary rows (cannot collide with a content hash in practice).
const SUMMARY_KEY: u64 = 0xF01D_5EED_0000_0001;

/// The cells of a fold summary row: `+ 42 líneas plegadas`, in the muted color.
fn summary_cells(hidden: u64, fg: theme::Rgba, bg: Rgb8, cols: usize) -> Vec<CellView> {
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let fg = Rgb8::new(to8(fg.r), to8(fg.g), to8(fg.b));
    let plural = if hidden == 1 { "" } else { "s" };
    let text = format!("+ {hidden} línea{plural} plegada{plural} · clic para desplegar");
    let blank = CellView {
        ch: ' ',
        fg,
        bg,
        flags: CellFlags::default(),
    };
    let mut cells: Vec<CellView> = text
        .chars()
        .take(cols)
        .map(|ch| CellView { ch, ..blank })
        .collect();
    cells.resize(cols, blank);
    cells
}

/// Number of prepaints since startup (debug counter: must not grow while the terminal is idle).
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// Everything computed in `prepaint` and replayed in `paint`.
#[derive(Default)]
pub struct Frame {
    /// `(y, row)` for every viewport row.
    rows: Vec<(Pixels, Rc<CachedRow>)>,
    origin_x: Pixels,
    cell_width: Pixels,
    cell_height: Pixels,
    cursor: Option<PaintQuad>,
    /// The selected cells (one quad per row), under the text.
    selection: Vec<PaintQuad>,
    /// Gutter markers of the command blocks (one thin bar per run of rows).
    gutter: Vec<PaintQuad>,
    /// Underline of the Ctrl-hovered path.
    underline: Option<PaintQuad>,
}

/// The paintable form of one row: independent of its y position.
#[derive(Default)]
struct CachedRow {
    /// Background runs `(start col, end col exclusive, color)`.
    backgrounds: Vec<(usize, usize, Rgb8)>,
    /// Shaped text segments with their start column.
    lines: Vec<(usize, ShapedLine)>,
}

/// Everything that invalidates every cached row at once.
#[derive(Clone, Copy, PartialEq)]
struct Epoch {
    cell_width: f32,
    cell_height: f32,
    scale: f32,
    /// Palette and background: a theme change restyles every row.
    colors: TerminalColors,
    family: &'static str,
    font_size: f32,
    /// Smart tint colours (`None` = off): switching it, or a theme change, restyles every row.
    tint: Option<TintColors>,
}

/// The theme colours the smart tint paints with.
#[derive(Clone, Copy, PartialEq)]
struct TintColors {
    error: Rgb8,
    warning: Rgb8,
    success: Rgb8,
    muted: Rgb8,
    accent: Rgb8,
    command: Rgb8,
    subcommand: Rgb8,
    flag: Rgb8,
    string: Rgb8,
}

impl TintColors {
    /// Semantic colours of the theme, pulled a little toward the terminal foreground so a tinted
    /// word reads as part of the text, not as a highlighter.
    fn of(theme: &theme::Theme) -> Self {
        let fg = rgb8_of(theme.terminal.foreground);
        let c = theme.colors;
        let mix = |x: theme::Rgba, t: f32| blend(fg, rgba8(x), t);
        // The typed command: the accent for the program, the info blue for subcommands, and the
        // terminal's own cyan and green (the colours PSReadLine uses for options and strings).
        let ansi = |i: usize| blend(fg, rgb8_of(theme.terminal.ansi[i]), 0.85);
        Self {
            error: mix(c.error, 0.85),
            warning: mix(c.warning, 0.85),
            success: mix(c.success, 0.80),
            muted: mix(c.muted, 1.0),
            accent: mix(c.accent, 0.80),
            command: mix(c.accent, 0.80),
            subcommand: mix(c.info, 0.80),
            flag: ansi(6),
            string: ansi(2),
        }
    }

    fn pick(&self, tint: Tint) -> Rgb8 {
        match tint {
            Tint::Error => self.error,
            Tint::Warning => self.warning,
            Tint::Success => self.success,
            Tint::Muted => self.muted,
            Tint::Accent => self.accent,
            Tint::Command => self.command,
            Tint::Subcommand => self.subcommand,
            Tint::Flag => self.flag,
            Tint::String => self.string,
        }
    }
}

fn rgba8(c: theme::Rgba) -> Rgb8 {
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Rgb8::new(to8(c.r), to8(c.g), to8(c.b))
}

/// `from` moved `t` (0..=1) of the way to `to`.
fn blend(from: Rgb8, to: Rgb8, t: f32) -> Rgb8 {
    let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    Rgb8::new(m(from.r, to.r), m(from.g, to.g), m(from.b, to.b))
}

struct CacheEntry {
    last_used: u64,
    row: Rc<CachedRow>,
}

/// Per-view paint state that survives between frames: the snapshot buffer and the row cache.
#[derive(Default)]
pub struct PaintState {
    pub(crate) snap: Snapshot,
    rows: HashMap<u64, CacheEntry>,
    epoch: Option<Epoch>,
    fonts: Option<Fonts>,
    generation: u64,
}

/// Style attributes that force a new `TextRun` when they change.
#[derive(Clone, Copy, PartialEq)]
struct RunStyle {
    fg: Rgb8,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

/// A contiguous piece of a row that is shaped as one line.
struct Segment {
    col: usize,
    text: String,
    runs: Vec<TextRun>,
    last_style: Option<RunStyle>,
}

impl Segment {
    fn new(col: usize) -> Self {
        Self {
            col,
            text: String::new(),
            runs: Vec::new(),
            last_style: None,
        }
    }

    fn push(&mut self, ch: char, style: RunStyle, fonts: &Fonts) {
        self.text.push(ch);
        let len = ch.len_utf8();
        if self.last_style == Some(style)
            && let Some(run) = self.runs.last_mut()
        {
            run.len += len;
            return;
        }
        self.last_style = Some(style);
        self.runs.push(TextRun {
            len,
            font: fonts.pick(style.bold, style.italic),
            color: hsla(style.fg),
            background_color: None,
            underline: style.underline.then(|| UnderlineStyle {
                thickness: px(1.0),
                color: Some(hsla(style.fg)),
                wavy: false,
            }),
            strikethrough: style.strike.then(|| StrikethroughStyle {
                thickness: px(1.0),
                color: Some(hsla(style.fg)),
            }),
        });
    }

    /// Drops trailing spaces (they draw nothing), keeping `runs` consistent with `text`.
    fn trim_end(&mut self) {
        while self.text.ends_with(' ') {
            self.text.pop();
            if let Some(run) = self.runs.last_mut() {
                run.len -= 1;
                if run.len == 0 {
                    self.runs.pop();
                }
            }
        }
    }
}

struct Fonts {
    regular: Font,
    bold: Font,
    italic: Font,
    bold_italic: Font,
}

impl Fonts {
    fn new(family: &'static str) -> Self {
        let base = font(family);
        let with = |weight, style| Font {
            weight,
            style,
            ..base.clone()
        };
        Self {
            regular: base.clone(),
            bold: with(FontWeight::BOLD, FontStyle::Normal),
            italic: with(FontWeight::NORMAL, FontStyle::Italic),
            bold_italic: with(FontWeight::BOLD, FontStyle::Italic),
        }
    }

    fn pick(&self, bold: bool, italic: bool) -> Font {
        match (bold, italic) {
            (false, false) => self.regular.clone(),
            (true, false) => self.bold.clone(),
            (false, true) => self.italic.clone(),
            (true, true) => self.bold_italic.clone(),
        }
    }
}

impl gpui::Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Frame;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let view = self.view.read(cx);
        let metrics = view.metrics(window);
        let (cw, ch) = (metrics.width, metrics.height);
        let mut frame = Frame {
            origin_x: bounds.origin.x,
            cell_width: cw,
            cell_height: ch,
            ..Frame::default()
        };
        let Some(session) = &view.session else {
            return frame;
        };

        // Resize only when the grid size changed (Session::resize is a no-op otherwise).
        let cols = ((bounds.size.width / cw).floor() as usize).clamp(2, 1000);
        let rows = ((bounds.size.height / ch).floor() as usize).clamp(1, 1000);
        session.resize(
            cols as u16,
            rows as u16,
            f32::from(cw) as u16,
            f32::from(ch) as u16,
        );

        let theme = view.theme;
        let mut state = view.paint_state.borrow_mut();
        let state = &mut *state;
        session.snapshot_into(&mut state.snap);
        let snap = &state.snap;
        view.app_cursor.set(snap.app_cursor);
        view.display_offset.set(snap.display_offset);

        let default_bg = rgb8_of(theme.terminal.background);
        let cursor_color = hsla(rgb8_of(theme.terminal.cursor));
        let focused = view.focus_handle.is_focused(window) && window.is_window_active();
        let cursor_style = cx
            .try_global::<TermSettings>()
            .map_or(CursorStyle::Block, |s| s.cursor_style);
        // Only a block cursor inverts the glyph under it (the bar and the underline leave it).
        let block_cursor = focused && cursor_style == CursorStyle::Block;
        let font_size = px(theme.typography.mono_size);
        let origin = bounds.origin;

        // Anything that changes how a row looks for the same cell content drops the whole cache.
        let epoch = Epoch {
            cell_width: f32::from(cw),
            cell_height: f32::from(ch),
            scale: window.scale_factor(),
            colors: theme.terminal,
            family: theme.typography.mono_family,
            font_size: theme.typography.mono_size,
            tint: cx
                .try_global::<TermSettings>()
                .is_none_or(|s| s.smart_tint)
                .then(|| TintColors::of(&theme)),
        };
        let tint = epoch.tint;
        if state.epoch != Some(epoch) {
            state.rows.clear();
            state.fonts = Some(Fonts::new(epoch.family));
            state.epoch = Some(epoch);
        }
        let fonts = state.fonts.get_or_insert_with(|| Fonts::new(epoch.family));
        state.generation += 1;
        let generation = state.generation;

        // Which rows to paint: the viewport as is, or (with command blocks) with folded output
        // collapsed into a summary row.
        let ui = &view.block_ui;
        ui.cell.set((f32::from(cw), f32::from(ch)));
        ui.origin.set(origin);
        view.compute_vis_rows(session, snap.rows, snap.display_offset == 0);
        let vis = ui.rows.borrow();

        let mut shaped = 0usize;
        frame.rows.reserve(vis.len());
        for (vi, v) in vis.iter().enumerate() {
            let y = origin.y + ch * vi as f32;
            if let Some(hidden) = v.summary {
                let key = SUMMARY_KEY ^ hidden.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                let entry = state.rows.entry(key).or_insert_with(|| {
                    shaped += 1;
                    let cells = summary_cells(hidden, theme.colors.muted, default_bg, snap.cols);
                    CacheEntry {
                        last_used: 0,
                        row: Rc::new(build_row(
                            &cells, None, None, None, default_bg, fonts, font_size, cw, window,
                        )),
                    }
                });
                entry.last_used = generation;
                frame.rows.push((y, entry.row.clone()));
                continue;
            }
            let Some(r) = v.term_row else { continue };
            let Some(row) = snap.lines.get(r) else {
                continue;
            };
            // Only the cursor row depends on something besides its cells (the glyph under a block
            // cursor is drawn in the background color).
            let block_col = snap
                .cursor
                .filter(|&(cr, _)| block_cursor && cr == r)
                .map(|(_, c)| c);
            let key = match block_col {
                Some(c) => snap.row_hash[r] ^ (c as u64 + 1).wrapping_mul(0xA24B_AED4_963E_E407),
                None => snap.row_hash[r],
            };
            // A typed command is tinted word by word, so where it starts is part of the key.
            let input = snap.command_inputs.get(r).copied().flatten();
            let key = key
                ^ input.map_or(0, |ci| {
                    (ci.col as u64 * 2 + u64::from(ci.head) + 1).wrapping_mul(0x5851_F42D_4C95_7F2D)
                });
            let entry = state.rows.entry(key).or_insert_with(|| {
                shaped += 1;
                CacheEntry {
                    last_used: 0,
                    row: Rc::new(build_row(
                        row,
                        block_col,
                        tint.as_ref(),
                        input,
                        default_bg,
                        fonts,
                        font_size,
                        cw,
                        window,
                    )),
                }
            });
            entry.last_used = generation;
            frame.rows.push((y, entry.row.clone()));
        }
        state.rows.retain(|_, e| e.last_used == generation);

        // Gutter: a thin marker per block, colored by its state.
        if !ui.blocks.is_empty() {
            let c = theme.colors;
            for (a, b, id) in block_layout::gutter_runs(&vis) {
                let (color, dashed) = match block_layout::find_block(&ui.blocks, id)
                    .map(|bl| bl.state)
                {
                    Some(BlockState::Failed) => (gpui::Hsla::from(c.error), false),
                    Some(BlockState::Running) => (gpui::Hsla::from(c.accent), true),
                    Some(BlockState::Succeeded) | None => {
                        (gpui::Hsla::from(c.muted).opacity(0.35), false)
                    }
                    Some(BlockState::Unknown) => (gpui::Hsla::from(c.muted).opacity(0.5), false),
                };
                let x = origin.x - px(GUTTER_X);
                let top = origin.y + ch * a as f32 + px(2.0);
                let bottom = origin.y + ch * (b + 1) as f32 - px(2.0);
                if bottom <= top {
                    continue;
                }
                if dashed {
                    // Running: bars (a static "spinner", no timer) instead of a solid line.
                    let (on, off) = (px(4.0), px(3.0));
                    let mut y = top;
                    while y < bottom {
                        let h = on.min(bottom - y);
                        frame
                            .gutter
                            .push(fill(Bounds::new(point(x, y), size(px(GUTTER_W), h)), color));
                        y += on + off;
                    }
                } else {
                    frame.gutter.push(fill(
                        Bounds::new(point(x, top), size(px(GUTTER_W), bottom - top)),
                        color,
                    ));
                }
            }
        }
        // Ctrl/Shift-hovered path or URL.
        if let Some((vi, link)) = &ui.link {
            let cols = link.cols();
            let x = origin.x + cw * cols.start as f32;
            let w = cw * (cols.end - cols.start) as f32;
            let y = origin.y + ch * (*vi + 1) as f32 - px(2.0);
            frame.underline = Some(fill(
                Bounds::new(point(x, y), size(w, px(1.0))),
                gpui::Hsla::from(theme.colors.accent),
            ));
        }

        let n = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 {
            log::info!(
                "[startup] first terminal frame prepared at {} since process start",
                crate::mem::uptime_label()
            );
        }
        log::debug!(
            "terminal frame #{n}: shaped {shaped}/{} rows, cache {} rows",
            snap.rows,
            state.rows.len()
        );

        // Cursor.
        view.cursor_bounds.set(None);
        view.cursor_shape.set(None);
        let cursor_vis = snap.cursor.and_then(|(cr, cc)| {
            vis.iter()
                .position(|v| v.term_row == Some(cr))
                .map(|vi| (cr, vi, cc))
        });
        if let Some((cr, cvi, cc)) = cursor_vis {
            let wide = snap
                .lines
                .get(cr)
                .and_then(|l| l.get(cc))
                .is_some_and(|c| c.flags.wide);
            let width = if wide { cw * 2.0 } else { cw };
            let cb = Bounds::new(
                point(origin.x + cw * cc as f32, origin.y + ch * cvi as f32),
                size(width, ch),
            );
            view.cursor_bounds.set(Some(cb));
            let shape = cursor_shape(cursor_style, cb);
            view.cursor_shape.set(Some(shape));
            frame.cursor = Some(match (cursor_style, focused) {
                (CursorStyle::Block, true) => fill(shape, cursor_color),
                (CursorStyle::Block, false) => outline(shape, cursor_color, BorderStyle::Solid),
                (_, true) => fill(shape, cursor_color),
                (_, false) => fill(shape, cursor_color.opacity(0.5)),
            });
        }

        // Selection: the cells between the anchor and the pointer, a quad per row.
        if let Some(sel) = snap.selection {
            let color = hsla(rgb8_of(theme.terminal.selection));
            for (vi, v) in vis.iter().enumerate() {
                let Some(r) = v.term_row else { continue };
                if let Some(cols) = sel.cols_in(r, snap.cols) {
                    let bounds = Bounds::new(
                        point(origin.x + cw * cols.start as f32, origin.y + ch * vi as f32),
                        size(cw * (cols.end - cols.start) as f32, ch),
                    );
                    frame.selection.push(fill(bounds, color));
                }
            }
        }
        frame
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        frame: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.view.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );

        let (x0, cw, ch) = (frame.origin_x, frame.cell_width, frame.cell_height);
        for (y, row) in &frame.rows {
            for &(start, end, color) in &row.backgrounds {
                window.paint_quad(bg_quad(x0, *y, cw, ch, start, end, color));
            }
        }
        for q in frame.selection.drain(..) {
            window.paint_quad(q);
        }
        if let Some(cursor) = frame.cursor.take() {
            window.paint_quad(cursor);
        }
        for q in frame.gutter.drain(..) {
            window.paint_quad(q);
        }
        for (y, row) in &frame.rows {
            for (col, line) in &row.lines {
                let origin = point(x0 + cw * *col as f32, *y);
                if let Err(e) = line.paint(origin, ch, window, cx) {
                    log::warn!("failed to paint terminal line: {e}");
                }
            }
        }
        if let Some(u) = frame.underline.take() {
            window.paint_quad(u);
        }
    }
}

/// Builds the paintable form of one row (backgrounds + shaped text segments).
#[allow(clippy::too_many_arguments)]
fn build_row(
    row: &[CellView],
    block_col: Option<usize>,
    tint: Option<&TintColors>,
    input: Option<CommandInput>,
    default_bg: Rgb8,
    fonts: &Fonts,
    font_size: Pixels,
    cw: Pixels,
    window: &mut Window,
) -> CachedRow {
    let mut out = CachedRow::default();
    let tints = tint.and_then(|t| tint_colors_of(row, t, input));

    // Backgrounds: merge adjacent cells with the same non-default bg into one run.
    let mut run: Option<(usize, usize, Rgb8)> = None; // (start col, end col exclusive, bg)
    for (c, cell) in row.iter().enumerate() {
        let bg = (cell.bg != default_bg).then_some(cell.bg);
        match (&mut run, bg) {
            (Some((_, end, rbg)), Some(b)) if *rbg == b && *end == c => *end = c + 1,
            (slot, bg) => {
                if let Some(done) = slot.take() {
                    out.backgrounds.push(done);
                }
                *slot = bg.map(|b| (c, c + 1, b));
            }
        }
    }
    out.backgrounds.extend(run);

    // Text segments.
    let mut seg: Option<Segment> = None;
    let flush = |seg: &mut Option<Segment>, out: &mut CachedRow, window: &mut Window| {
        if let Some(mut s) = seg.take() {
            s.trim_end();
            if s.text.is_empty() {
                return;
            }
            let line = window.text_system().shape_line(
                SharedString::from(s.text),
                font_size,
                &s.runs,
                Some(cw),
            );
            out.lines.push((s.col, line));
        }
    };
    for (c, cell) in row.iter().enumerate() {
        if cell.flags.wide_spacer {
            continue;
        }
        let under_block_cursor = block_col == Some(c);
        let fg_override = if under_block_cursor {
            Some(default_bg)
        } else {
            tints.as_ref().and_then(|t| t[c])
        };
        let style = run_style(cell, fg_override);
        let ch_ = if cell.ch.is_control() { ' ' } else { cell.ch };
        if cell.flags.wide {
            flush(&mut seg, &mut out, window);
            let mut s = Segment::new(c);
            s.push(ch_, style, fonts);
            seg = Some(s);
            flush(&mut seg, &mut out, window);
            continue;
        }
        if seg.is_none() {
            if ch_ == ' ' && !style.underline && !style.strike {
                continue; // never start a segment on blank space
            }
            seg = Some(Segment::new(c));
        }
        if let Some(s) = &mut seg {
            s.push(ch_, style, fonts);
        }
    }
    flush(&mut seg, &mut out, window);
    out
}

/// The smart tint of a row: per cell, the colour to use instead of the default foreground.
/// `None` when nothing in the row is eligible (no uncoloured text), which is the common case of
/// coloured output and blank rows: then the classifier does not even run.
fn tint_colors_of(
    row: &[CellView],
    colors: &TintColors,
    input: Option<CommandInput>,
) -> Option<Vec<Option<Rgb8>>> {
    if !row
        .iter()
        .any(|c| c.flags.default_fg && c.ch != ' ' && !c.flags.wide_spacer)
    {
        return None;
    }
    let mut text = String::with_capacity(row.len());
    let mut starts = Vec::with_capacity(row.len());
    for cell in row {
        starts.push(text.len());
        if !cell.flags.wide_spacer {
            text.push(if cell.ch.is_control() { ' ' } else { cell.ch });
        }
    }
    let mut spans = Vec::new();
    match input {
        // A typed command: its words only, the prompt before it is left alone.
        Some(ci) => {
            let from = starts.get(ci.col).copied().unwrap_or(text.len());
            classify_command_tint(&text, from, ci.head, &mut spans);
        }
        None => classify_tint(&text, &mut spans),
    }
    let mut any = false;
    let out: Vec<Option<Rgb8>> = row
        .iter()
        .enumerate()
        .map(|(i, cell)| {
            if !cell.flags.default_fg || cell.flags.wide_spacer || cell.ch == ' ' {
                return None;
            }
            let t = spans.get(starts[i]).copied().flatten()?;
            any = true;
            Some(colors.pick(t))
        })
        .collect();
    any.then_some(out)
}

/// Thickness of the bar and underline cursors, in logical pixels.
const CURSOR_THIN: f32 = 2.0;

/// The part of the cell `cell` a cursor of `style` covers.
pub(crate) fn cursor_shape(style: CursorStyle, cell: Bounds<Pixels>) -> Bounds<Pixels> {
    match style {
        CursorStyle::Block => cell,
        CursorStyle::Bar => Bounds::new(
            cell.origin,
            size(px(CURSOR_THIN).min(cell.size.width), cell.size.height),
        ),
        CursorStyle::Underline => {
            let h = px(CURSOR_THIN).min(cell.size.height);
            Bounds::new(
                point(cell.origin.x, cell.origin.y + cell.size.height - h),
                size(cell.size.width, h),
            )
        }
    }
}

impl IntoElement for TerminalElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

fn rgb8_of(hex: u32) -> Rgb8 {
    Rgb8::new((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn bg_quad(
    x0: Pixels,
    y: Pixels,
    cw: Pixels,
    ch: Pixels,
    start: usize,
    end: usize,
    bg: Rgb8,
) -> PaintQuad {
    let bounds = Bounds::new(
        point(x0 + cw * start as f32, y),
        size(cw * (end - start) as f32, ch),
    );
    fill(bounds, hsla(bg))
}

fn run_style(cell: &CellView, fg_override: Option<Rgb8>) -> RunStyle {
    RunStyle {
        fg: fg_override.unwrap_or(cell.fg),
        bold: cell.flags.bold,
        italic: cell.flags.italic,
        underline: cell.flags.underline,
        strike: cell.flags.strikethrough,
    }
}

impl PaintState {
    /// Is the smart tint applied to the rows painted last? (Follows `terminal.smart_tint` live.)
    /// Solo lo usan los tests de `terminal_view/settings_tests.rs`.
    #[cfg(test)]
    pub(crate) fn tint_enabled(&self) -> bool {
        self.epoch.is_some_and(|e| e.tint.is_some())
    }
}

#[cfg(test)]
mod tint_tests {
    use super::*;

    const RED: Rgb8 = Rgb8::new(200, 0, 0);

    fn colors() -> TintColors {
        TintColors {
            error: Rgb8::new(1, 1, 1),
            warning: Rgb8::new(2, 2, 2),
            success: Rgb8::new(3, 3, 3),
            muted: Rgb8::new(4, 4, 4),
            accent: Rgb8::new(5, 5, 5),
            command: Rgb8::new(6, 6, 6),
            subcommand: Rgb8::new(7, 7, 7),
            flag: Rgb8::new(8, 8, 8),
            string: Rgb8::new(9, 9, 9),
        }
    }

    /// A row of cells; `colored` marks the characters in `colored_range` as set by the program.
    fn row(text: &str, colored: std::ops::Range<usize>) -> Vec<CellView> {
        text.chars()
            .enumerate()
            .map(|(i, ch)| CellView {
                ch,
                fg: if colored.contains(&i) {
                    RED
                } else {
                    Rgb8::new(230, 230, 230)
                },
                bg: Rgb8::default(),
                flags: CellFlags {
                    default_fg: !colored.contains(&i),
                    ..CellFlags::default()
                },
            })
            .collect()
    }

    #[test]
    fn uncoloured_error_text_gets_the_error_colour() {
        let cells = row("error: could not compile src/main.rs:4:5", 0..0);
        let t = tint_colors_of(&cells, &colors(), None).expect("tinted");
        assert_eq!(t[0], Some(colors().error));
        assert_eq!(t[8], Some(colors().error), "the whole message");
        let path = "error: could not compile ".len();
        assert_eq!(t[path], Some(colors().accent), "the path is accented");
    }

    #[test]
    fn colours_set_by_the_program_are_never_overridden() {
        // `error:` already red (SGR); the rest of the line is plain.
        let cells = row("error: boom", 0..6);
        let t = tint_colors_of(&cells, &colors(), None).expect("tinted");
        for (i, c) in t.iter().take(6).enumerate() {
            assert_eq!(*c, None, "cell {i} was coloured by the program");
        }
        assert_eq!(t[7], Some(colors().error), "plain text after it is tinted");
        // a fully coloured row is not even classified
        assert!(tint_colors_of(&row("error: boom", 0..11), &colors(), None).is_none());
    }

    #[test]
    fn rows_without_anything_to_tint_return_nothing() {
        for text in ["", "      ", "hello world", r"PS C:\Users\me>"] {
            assert!(
                tint_colors_of(&row(text, 0..0), &colors(), None).is_none(),
                "{text:?}"
            );
        }
    }

    #[test]
    fn wide_characters_keep_their_columns() {
        let mut cells = row("日 src/a.rs:3", 0..0);
        // `日` is a wide cell followed by its spacer: insert the spacer like the snapshot does.
        cells[0].flags.wide = true;
        cells.insert(
            1,
            CellView {
                ch: ' ',
                flags: CellFlags {
                    wide_spacer: true,
                    ..CellFlags::default()
                },
                ..cells[0]
            },
        );
        let t = tint_colors_of(&cells, &colors(), None).expect("tinted");
        assert_eq!(t.len(), cells.len());
        let e = cells.iter().position(|c| c.ch == 's').expect("s");
        assert_eq!(t[e], Some(colors().accent));
        assert_eq!(t[0], None);
    }

    #[test]
    fn a_typed_command_is_tinted_from_its_start_only() {
        let cells = row("PS> aws ssm --target x", 0..0);
        let input = Some(CommandInput { col: 4, head: true });
        let t = tint_colors_of(&cells, &colors(), input).expect("tinted");
        assert_eq!(t[3], None, "the prompt is left alone");
        assert_eq!(t[4], Some(colors().command), "program");
        assert_eq!(t[8], Some(colors().subcommand), "subcommand");
        assert_eq!(t[15], Some(colors().flag), "option");
        // Without the command rule the same words are output: no program colour.
        let out = tint_colors_of(&cells, &colors(), None);
        assert!(out.is_none_or(|v| v[4] != Some(colors().command)));
    }

    /// 20 000 rows of mixed build output: the tint is a one-off cost per changed row (the painter
    /// caches by row hash), and it must stay in the microseconds.
    #[test]
    fn tinting_a_large_buffer_stays_in_microseconds_per_row() {
        let lines = [
            r"   Compiling selachi v0.1.0 (C:\Users\me\Desktop\Terminal)",
            "error[E0308]: mismatched types",
            "  --> crates/app/src/terminal_view.rs:420:13",
            "test terminal::tests::a ... ok",
            "GET /api/users 200 12ms",
            "plain output that has nothing special in it at all, just text",
            "    at Object.<anonymous> (/app/x.js:10:5)",
            "added 120 packages in 4s",
        ];
        let rows: Vec<Vec<CellView>> = (0..20_000)
            .map(|i| {
                let mut r = row(lines[i % lines.len()], 0..0);
                r.resize(
                    160,
                    CellView {
                        ch: ' ',
                        fg: Rgb8::default(),
                        bg: Rgb8::default(),
                        flags: CellFlags {
                            default_fg: true,
                            ..CellFlags::default()
                        },
                    },
                );
                r
            })
            .collect();
        let c = colors();
        let start = std::time::Instant::now();
        let tinted = rows
            .iter()
            .filter(|r| tint_colors_of(r, &c, None).is_some())
            .count();
        let per_row = start.elapsed() / rows.len() as u32;
        assert!(tinted > rows.len() / 2, "{tinted} tinted");
        assert!(
            per_row < std::time::Duration::from_micros(150),
            "{per_row:?} per row"
        );
        eprintln!(
            "smart tint: {per_row:?} per 160-column row over {} rows",
            rows.len()
        );
    }
}
