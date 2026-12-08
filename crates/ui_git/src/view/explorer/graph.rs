//! Pure helpers and painting pieces of the explorer: graph lanes, ref pills, quiet labels and
//! icons, the file rows of a commit or comparison, and short hashes.
//!
//! Moved out of `explorer.rs`.

use git_svc::{CommitFile, RefKind, RefLabel};
use gpui::{
    AnyElement, App, ClickEvent, Hsla, PathBuilder, Rgba, SharedString, Window, canvas, div,
    point, prelude::*, px,
};
use theme::{Radius, Theme, rgb};
use ui_kit::{Icon, Tooltip, icon};

use crate::fmt::truncate_end;
use crate::graph::{COLORS, GraphRow, MAX_COLS};
use crate::sections::{FileRow, Section};
use crate::widgets::alpha;

use super::COL_W;

// ---------------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------------

/// Which of the five line colors a graph slot uses.
pub(super) fn lane_colors(theme: &Theme) -> [Hsla; COLORS] {
    let c = theme.colors;
    let ansi = |i: usize| -> Hsla { rgb(theme.terminal.ansi[i]).into() };
    [
        c.accent.into(),
        c.success.into(),
        c.warning.into(),
        c.info.into(),
        ansi(5),
        ansi(6),
    ]
}

fn stroke(window: &mut Window, color: Hsla, pts: &[(f32, f32)]) {
    let mut pb = PathBuilder::stroke(px(1.6));
    for (i, (x, y)) in pts.iter().enumerate() {
        let p = point(px(*x), px(*y));
        if i == 0 {
            pb.move_to(p);
        } else {
            pb.line_to(p);
        }
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

fn dot(window: &mut Window, color: Hsla, cx: f32, cy: f32, r: f32) {
    let mut pb = PathBuilder::fill();
    let steps = 14;
    for s in 0..steps {
        let a = (s as f32 / steps as f32) * std::f32::consts::TAU;
        let p = point(px(cx + r * a.cos()), px(cy + r * a.sin()));
        if s == 0 {
            pb.move_to(p);
        } else {
            pb.line_to(p);
        }
    }
    pb.close();
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

/// One line of the graph: color slot and its points.
pub type Segment = (usize, Vec<(f32, f32)>);

/// The lines and the dot of one row, as segments `(color slot, points)` and the dot position.
/// Pure (no painting) so a test can check the shapes. Coordinates are relative to the cell.
pub fn graph_segments(row: &GraphRow, h: f32) -> (Vec<Segment>, (f32, f32)) {
    let x = |c: usize| COL_W * c.min(MAX_COLS - 1) as f32 + COL_W / 2.0;
    let mid = h / 2.0;
    let mut segs: Vec<(usize, Vec<(f32, f32)>)> = Vec::new();
    for (c, lane) in row.up.iter().enumerate() {
        let Some(color) = *lane else { continue };
        if c == row.col {
            segs.push((color, vec![(x(c), 0.0), (x(c), mid)]));
        } else if row.merges_in.iter().any(|(mc, _)| *mc == c) {
            segs.push((color, vec![(x(c), 0.0), (x(row.col), mid)]));
        } else if row.down.get(c).is_some_and(Option::is_some) {
            segs.push((color, vec![(x(c), 0.0), (x(c), h)]));
        }
    }
    // A lane that is new at this row (no line above) starts at the dot.
    for (c, lane) in row.down.iter().enumerate() {
        let Some(color) = *lane else { continue };
        if c == row.col {
            segs.push((color, vec![(x(c), mid), (x(c), h)]));
        } else if row.up.get(c).copied().flatten().is_none() {
            segs.push((color, vec![(x(row.col), mid), (x(c), h)]));
        }
    }
    // Forks that join a lane which already existed.
    for (c, color) in &row.forks_out {
        if row.up.get(*c).copied().flatten().is_some() {
            segs.push((*color, vec![(x(row.col), mid), (x(*c), h)]));
        }
    }
    (segs, (x(row.col), mid))
}

/// The graph cell of a row: `cols` columns wide, `h` tall.
pub(super) fn graph_cell(theme: &Theme, row: GraphRow, cols: usize, h: f32) -> AnyElement {
    let colors = lane_colors(theme);
    let theme_bg: Hsla = theme.colors.surface_1.into();
    canvas(
        |_, _, _| {},
        move |bounds, (), window: &mut Window, _cx: &mut App| {
            let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let (segs, (dx, dy)) = graph_segments(&row, h);
            for (color, pts) in segs {
                let pts: Vec<(f32, f32)> = pts.iter().map(|(x, y)| (ox + x, oy + y)).collect();
                stroke(window, colors[color % COLORS], &pts);
            }
            let lane = colors[row.color % COLORS];
            dot(window, lane, ox + dx, oy + dy, 3.6);
            if row.merge {
                // Merge node: a ring (a hole in the dot, 1.4px of lane color left around it).
                dot(window, theme_bg, ox + dx, oy + dy, 1.8);
            }
        },
    )
    .w(px(cols as f32 * COL_W))
    .h(px(h))
    .flex_none()
    .into_any_element()
}

/// A ref pill. `lane` (the lane color of the commit it labels) tints local and remote branches
/// and tags so a label matches its line in the graph; `HEAD` and the current branch keep the
/// accent. Without a lane (branch list, detail) the kind decides the color.
pub(super) fn ref_pill(theme: &Theme, r: &RefLabel, lane: Option<Hsla>) -> AnyElement {
    let c = theme.colors;
    let color = match (r.kind, r.current) {
        (RefKind::Head, _) | (RefKind::Local, true) => c.accent,
        _ if lane.is_some() => lane.map(Rgba::from).unwrap_or(c.accent),
        (RefKind::Local, false) => c.success,
        (RefKind::Remote, _) => c.info,
        (RefKind::Tag, _) => c.warning,
    };
    div()
        .h(px(16.0))
        .flex_none()
        .px(px(6.0))
        .flex()
        .items_center()
        .gap(px(3.0))
        .rounded(px(Radius::CHIP))
        .bg(alpha(color, 0.16))
        .text_color(color)
        .text_size(px(theme.typography.ui_size_xs))
        .whitespace_nowrap()
        .when(r.kind == RefKind::Tag, |d| {
            d.child(icon(Icon::Tag, 10.0, color))
        })
        .child(truncate_end(&r.name, 24))
        .into_any_element()
}

pub(super) fn muted_text(theme: &Theme, t: impl Into<SharedString>) -> gpui::Div {
    div()
        .px(px(6.0))
        .py(px(4.0))
        .text_size(px(theme.typography.ui_size_sm))
        .text_color(theme.colors.muted)
        .child(t.into())
}

/// A 22 px quiet square with a pixel icon.
pub(super) fn icon_action(
    id: impl Into<SharedString>,
    theme: &Theme,
    ic: Icon,
    tip: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let c = theme.colors;
    div()
        .id(id.into())
        .block_mouse_except_scroll()
        .size(px(22.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(Radius::CHIP))
        .cursor_pointer()
        .hover(move |s| s.bg(c.surface_3))
        .tooltip(Tooltip::text(theme, tip))
        .on_click(move |e, w, cx| on_click(e, w, cx))
        .child(icon(ic, 16.0, c.muted))
}

pub(super) fn file_rows_of(files: &[CommitFile], limit: usize) -> Vec<FileRow> {
    files
        .iter()
        .take(limit)
        .map(|f| FileRow {
            section: Section::Changes,
            path: f.path.clone(),
            text: crate::fmt::slashes(&f.path),
            letter: f.status.letter(),
            orig: f.old_path.clone(),
            counts: (!f.binary).then_some((f.added, f.removed)),
            counted: true,
        })
        .collect()
}

pub(super) fn short(h: &str) -> String {
    h.chars().take(7).collect()
}
