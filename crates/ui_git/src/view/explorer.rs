//! The history browser and the branch explorer: commit list with graph lanes, search, the detail
//! of a commit (message, files, inline diff), the branch list and comparisons.
//!
//! * Compact (tabs): "Historial" and "Ramas" are tabs; a selected commit replaces the list (with a
//!   back button).
//! * Wider: they open as a full view (header button "Ramas", history header "Ver todo") with a
//!   small bar to switch; from [`SPLIT_FROM_PX`] the list and the detail sit side by side.

use std::time::{Duration, SystemTime};

use git_svc::{
    Branch, CommitDetail, CommitFile, CommitFileStatus, CompareMode, Comparison, LogEntry, RefKind,
    RefLabel,
};
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Entity, FontWeight, Hsla, Rgba, InteractiveElement,
    IntoElement, ParentElement, PathBuilder, SharedString, StatefulInteractiveElement, Styled,
    Window, canvas, div, point, prelude::*, px,
};
use theme::{Radius, Theme, rgb};
use ui_kit::{
    ContextMenu, GhostButton, Icon, MenuItem, Pill, RowMenus, ScrollArea, Spinner, TabItem, Tabs,
    TextField, Tooltip, VirtualList, icon,
};

use super::{ComparePick, GitPanel, Tab, TextFieldEvent};
use crate::data::{DiffTarget, GitData, revision_to_open};
use crate::fmt::{plural, relative_time, truncate_end, unix_secs};
use crate::graph::{self, COLORS, GraphRow, MAX_COLS};
use crate::model::{CommitState, CompareState, CompareView, Fetch, GitModel};
use crate::sections::{FileRow, Section};
use crate::widgets::{alpha, diff_card, empty_state, file_row, hover_only};

/// Measured width from which the list and the detail sit side by side.
pub const SPLIT_FROM_PX: f32 = 620.0;
/// Height of a commit or branch row.
const ROW_H: f32 = 44.0;
/// Width of one graph column.
const COL_W: f32 = 12.0;
/// Files of a commit listed before "Mostrar todos".
const FILES_LIMIT: usize = 200;
/// Commits of a comparison listed.
const COMPARE_ROWS: usize = 40;
/// The label the "Comparar…" picker uses for the working tree.
pub const WORKTREE: &str = "árbol de trabajo";

/// One reference offered by the "Comparar…" picker.
struct CmpCandidate {
    /// What the row shows.
    label: String,
    /// What goes into the field (a revision, or [`WORKTREE`]).
    rev: String,
    hint: &'static str,
}

// ---------------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------------

/// Which of the five line colors a graph slot uses.
fn lane_colors(theme: &Theme) -> [Hsla; COLORS] {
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
fn graph_cell(theme: &Theme, row: GraphRow, cols: usize, h: f32) -> AnyElement {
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
fn ref_pill(theme: &Theme, r: &RefLabel, lane: Option<Hsla>) -> AnyElement {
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

fn muted_text(theme: &Theme, t: impl Into<SharedString>) -> gpui::Div {
    div()
        .px(px(6.0))
        .py(px(4.0))
        .text_size(px(theme.typography.ui_size_sm))
        .text_color(theme.colors.muted)
        .child(t.into())
}

/// A 22 px quiet square with a pixel icon.
fn icon_action(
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

fn file_rows_of(files: &[CommitFile], limit: usize) -> Vec<FileRow> {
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

fn short(h: &str) -> String {
    h.chars().take(7).collect()
}

// ---------------------------------------------------------------------------------------------
// The panel's explorer views
// ---------------------------------------------------------------------------------------------

impl GitPanel {
    /// Opens the history / branches as a full view (wide layouts) or switches the tab (compact).
    pub fn open_explorer(&mut self, tab: Tab, cx: &mut gpui::Context<Self>) {
        if self.is_compact() {
            self.tab = tab;
        } else {
            self.full = Some(tab);
        }
        cx.notify();
    }

    /// The full explorer view currently open, if any.
    pub fn explorer(&self) -> Option<Tab> {
        self.full
    }

    pub fn close_explorer(&mut self, cx: &mut gpui::Context<Self>) {
        if self.full.take().is_some() {
            cx.notify();
        }
    }

    /// A comparison was started from a menu: show the branches tab once.
    pub(super) fn take_compare_request(&mut self, cx: &mut gpui::Context<Self>) {
        if self.model.update(cx, |m, _| m.take_compare_request()) {
            self.cmp_pick = None;
            self.open_explorer(Tab::Branches, cx);
        }
    }

    /// "Comparar…": fills the picker from the current branch and the working tree.
    pub(super) fn open_compare_picker(&mut self, cx: &mut gpui::Context<Self>) {
        let current = self
            .model
            .read(cx)
            .data()
            .and_then(|d| d.status.branch.clone())
            .unwrap_or_else(|| "HEAD".into());
        self.cmp_a.update(cx, |f, cx| f.set_text(&current, cx));
        self.cmp_b.update(cx, |f, cx| f.set_text(WORKTREE, cx));
        self.cmp_pick = Some(ComparePick { side_a: false });
        self.model.update(cx, |m, cx| m.ensure_history(cx));
        self.open_explorer(Tab::Branches, cx);
    }

    /// Runs the comparison configured in the picker (Enter or "Comparar").
    pub(super) fn run_compare_pick(&mut self, cx: &mut gpui::Context<Self>) {
        if self.cmp_pick.is_none() {
            return;
        }
        let a = self.cmp_a.read(cx).text().trim().to_string();
        let b = self.cmp_b.read(cx).text().trim().to_string();
        if a.is_empty() || b.is_empty() {
            return;
        }
        let target = (b != WORKTREE).then_some(b.as_str());
        let mode = self.compare_mode;
        self.cmp_pick = None;
        self.model
            .update(cx, |m, cx| m.compare(&a, target, mode, cx));
    }

    fn split(&self) -> bool {
        !self.is_compact() && self.width() >= SPLIT_FROM_PX
    }

    /// The bar of the full view: back to the changes, and the two explorers.
    pub(super) fn explorer_full(
        &mut self,
        tab: Tab,
        data: &GitData,
        window: &Window,
        cx: &mut gpui::Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let this = cx.entity();
        let back = {
            let this = this.clone();
            GhostButton::new("git-exp-back", &theme, "‹ Cambios")
                .on_click(move |_, _, cx| this.update(cx, |p, cx| p.close_explorer(cx)))
        };
        // The three explorers as one tab bar; the index maps back to the `Tab` it opens.
        const EXPLORER_TABS: [Tab; 3] = [Tab::History, Tab::Branches, Tab::Repos];
        let selected = EXPLORER_TABS.iter().position(|t| *t == tab).unwrap_or(0);
        let tabs = Tabs::new(
            "git-exp-tabs",
            &theme,
            [
                TabItem::new("Historial").icon(Icon::History),
                TabItem::new("Ramas").icon(Icon::GitBranch),
                TabItem::new("Repos").icon(Icon::Folder),
            ],
        )
        .compact(true)
        .selected(selected)
        .on_change(move |ix, _, cx| {
            if let Some(&t) = EXPLORER_TABS.get(ix) {
                this.update(cx, |p, cx| p.open_explorer(t, cx));
            }
        });
        let bar = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(back)
            .child(tabs);
        let body = match tab {
            Tab::Branches => self.branches_view(data, window, cx),
            Tab::Repos => self.repos_view(cx),
            _ => self.history_view(window, cx),
        };
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(bar)
            .child(body)
            .into_any_element()
    }

    // ----- history -------------------------------------------------------------------------

    pub(super) fn history_view(
        &mut self,
        window: &Window,
        cx: &mut gpui::Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        self.model.update(cx, |m, cx| m.ensure_history(cx));
        let (all_refs, fetch, selected) = {
            let h = self.model.read(cx).history();
            (h.all_refs, h.fetch.clone(), h.selected.is_some())
        };
        let model = self.model.clone();
        let m2 = self.model.clone();
        let this_cmp = cx.entity();
        let toolbar = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(div().flex_1().min_w_0().child(self.input_box(
                &self.hist_search,
                false,
                window,
                cx,
            )))
            .child(
                Pill::compact("git-hist-all", &theme)
                    .label("Todas")
                    .tooltip("Mostrar todas las ramas y etiquetas")
                    .active(all_refs)
                    .on_click(move |_, _, cx| {
                        model.update(cx, |m, cx| {
                            let all = !m.history().all_refs;
                            m.set_history_all(all, cx)
                        })
                    }),
            )
            .child(
                Pill::compact("git-hist-cmp", &theme)
                    .label("Comparar…")
                    .icon(Icon::GitBranch)
                    .tooltip("Comparar dos ramas, tags o commits")
                    .on_click(move |_, _, cx| {
                        this_cmp.update(cx, |p, cx| p.open_compare_picker(cx))
                    }),
            )
            .child(icon_action(
                "git-hist-reload",
                &theme,
                Icon::Update,
                "Actualizar",
                move |_, _, cx| m2.update(cx, |m, cx| m.reload_history(cx)),
            ));
        let hint = div()
            .flex_none()
            .px(px(4.0))
            .text_size(px(theme.typography.ui_size_xs))
            .text_color(theme.colors.muted)
            .child("Busca por mensaje, @autor o ruta:archivo");

        let content: AnyElement = match &fetch {
            Fetch::Failed(e) => empty_state(&theme, "No se pudo leer el historial", e),
            Fetch::NotLoaded | Fetch::Loading
                if self.model.read(cx).history().entries.is_empty() =>
            {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Spinner::new(theme.colors.accent))
                    .into_any_element()
            }
            _ if self.split() => {
                let list = self.commit_list(cx);
                let detail = self.commit_detail_view(false, cx);
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(list),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(detail),
                    )
                    .into_any_element()
            }
            _ if selected => self.commit_detail_view(true, cx),
            _ => self.commit_list(cx),
        };
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(toolbar)
            .child(hint)
            .child(content)
            .into_any_element()
    }

    fn commit_list(&mut self, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let (entries, graph, has_more, loading_more, selected, marked) = {
            let h = self.model.read(cx).history();
            (
                h.entries.clone(),
                h.graph.clone(),
                h.has_more,
                h.loading_more,
                h.selected.as_ref().map(|s| s.hash.clone()),
                h.marked.clone(),
            )
        };
        if entries.is_empty() {
            return empty_state(
                &theme,
                "Sin resultados",
                "Ningún commit coincide con la búsqueda.",
            );
        }
        let cols = if graph.is_empty() {
            0
        } else {
            graph::columns(&graph)
        };
        let width = self.width() * if self.split() { 0.5 } else { 1.0 };
        let budget = (((width - 40.0 - cols as f32 * COL_W) / 6.6) as usize).clamp(12, 90);
        let now = unix_secs(SystemTime::now());
        let model = self.model.clone();
        let more = self.model.clone();
        let t = theme;
        let menus = self.row_menus.clone();
        let picked = marked.clone();
        let list = VirtualList::new("git-commits", entries.len(), ROW_H, move |range, _, _| {
            range
                .filter_map(|i| entries.get(i).map(|e| (i, e)))
                .map(|(i, e)| {
                    let is_sel = selected.as_deref() == Some(e.hash.as_str());
                    let is_marked = picked.iter().any(|h| h == &e.hash);
                    let g = graph.get(i).cloned();
                    commit_row(&t, e, g, cols, is_sel, is_marked, budget, now, &model, &menus)
                })
                .collect()
        })
        .theme(&theme)
        .w_full()
        .flex_1()
        .min_h_0()
        .track_scroll(self.history_scroll.clone())
        .has_more(has_more)
        .loading_more(loading_more)
        .end_label("Fin del historial")
        .on_end_reached(move |_, cx| more.update(cx, |m, cx| m.history_more(cx)));
        if marked.len() < 2 {
            return list.into_any_element();
        }
        // Ctrl+clic marked two commits: offer the comparison and a way to clear the marks.
        let m_cmp = self.model.clone();
        let m_clear = self.model.clone();
        let bar = div()
            .flex_none()
            .w_full()
            .px(px(6.0))
            .py(px(4.0))
            .rounded(px(Radius::CONTROL))
            .bg(theme.colors.surface_2)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(theme.colors.muted)
                    .child(format!(
                        "2 commits seleccionados: {} y {}",
                        short(&marked[0]),
                        short(&marked[1])
                    )),
            )
            .child(
                GhostButton::new("git-cmp-marked", &theme, "Comparar seleccionados").on_click(
                    move |_, _, cx| m_cmp.update(cx, |m, cx| m.compare_marked(cx)),
                ),
            )
            .child(GhostButton::new("git-cmp-marked-clear", &theme, "Quitar").on_click(
                move |_, _, cx| {
                    m_clear.update(cx, |m, cx| m.clear_marked(cx));
                },
            ));
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(bar)
            .child(list)
            .into_any_element()
    }

    fn commit_detail_view(&mut self, back: bool, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let Some(sel) = self.model.read(cx).history().selected.clone() else {
            return empty_state(
                &theme,
                "Elige un commit",
                "Verás su mensaje, sus archivos y el diff de cada uno.",
            );
        };
        let this = cx.entity();
        let detail_scroll = self.scroll_handle("git-commit-detail");
        let mut col = ScrollArea::new("git-commit-detail", &theme)
            .flex_1()
            .min_h_0()
            .w_full()
            .track_scroll(detail_scroll)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .pb(px(8.0));
        if back {
            let model = self.model.clone();
            col = col.child(
                div().flex_none().flex().flex_row().child(
                    GhostButton::new("git-commit-back", &theme, "‹ Historial")
                        .on_click(move |_, _, cx| model.update(cx, |m, cx| m.close_commit(cx))),
                ),
            );
        }
        let detail = match &sel.state {
            CommitState::Loading => {
                return col
                    .child(muted_text(&theme, "Cargando commit…"))
                    .into_any_element();
            }
            CommitState::Failed(e) => {
                return col
                    .child(muted_text(
                        &theme,
                        format!("No se pudo leer el commit: {e}"),
                    ))
                    .into_any_element();
            }
            CommitState::Ready(d) => d.clone(),
        };
        let e = &detail.entry;
        let now = unix_secs(SystemTime::now());
        col = col
            .child(
                div()
                    .px(px(4.0))
                    .text_size(px(theme.typography.ui_size_lg))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text)
                    .child(e.subject.clone()),
            )
            .child(
                div()
                    .px(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .text_size(px(theme.typography.ui_size_sm))
                    .text_color(c.muted)
                    .child(format!("{} <{}>", e.author, e.email))
                    .child(format!(
                        "{} · hace {}",
                        detail.author_date,
                        relative_time(e.timestamp, now)
                    ))
                    .when(detail.committer != e.author, |d| {
                        d.child(format!("Confirmado por {}", detail.committer))
                    }),
            );
        // Hash, parents and refs.
        let mut chips: Vec<AnyElement> = vec![
            div()
                .font_family(theme.typography.mono_family)
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(c.muted)
                .child(short(&e.hash))
                .into_any_element(),
        ];
        chips.extend(e.refs.iter().map(|r| ref_pill(&theme, r, None)));
        col = col.child(
            div()
                .px(px(4.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .children(chips),
        );
        if !e.parents.is_empty() {
            let mut parents: Vec<AnyElement> = vec![
                div()
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child(if e.parents.len() > 1 {
                        "Padres"
                    } else {
                        "Padre"
                    })
                    .into_any_element(),
            ];
            for p in &e.parents {
                let model = self.model.clone();
                let hash = p.clone();
                parents.push(
                    GhostButton::new(
                        SharedString::from(format!("git-parent-{p}")),
                        &theme,
                        short(p),
                    )
                    .tooltip("Ir al commit padre")
                    .on_click(move |_, _, cx| model.update(cx, |m, cx| m.select_commit(&hash, cx)))
                    .into_any_element(),
                );
            }
            col = col.child(
                div()
                    .px(px(4.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.0))
                    .children(parents),
            );
        }
        col = col.child(self.commit_actions(&detail, &this, cx));
        if self.commit_branch_open {
            col = col.child(self.commit_branch_form(&detail, cx));
        }
        if !detail.body.is_empty() {
            col = col.child(
                div()
                    .w_full()
                    .p(px(8.0))
                    .rounded(px(Radius::CONTROL))
                    .bg(c.surface_0)
                    .flex()
                    .flex_col()
                    .text_size(px(theme.typography.ui_size_sm))
                    .text_color(c.text)
                    .children(detail.body.lines().map(|l| {
                        if l.trim().is_empty() {
                            div().h(px(6.0)).into_any_element()
                        } else {
                            div().child(l.to_string()).into_any_element()
                        }
                    })),
            );
        }
        col.child(self.commit_files(&detail, cx)).into_any_element()
    }

    fn commit_actions(
        &mut self,
        d: &CommitDetail,
        this: &Entity<GitPanel>,
        cx: &mut gpui::Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let hash = d.entry.hash.clone();
        let (h1, h2, h3) = (hash.clone(), hash.clone(), hash.clone());
        let (h4, h5, h6) = (hash.clone(), hash.clone(), hash);
        let summary = d.entry.subject.clone();
        let (m2, m3) = (self.model.clone(), self.model.clone());
        let (m4, m5, m6) = (self.model.clone(), self.model.clone(), self.model.clone());
        let this = this.clone();
        let busy = self.model.read(cx).gate().is_busy();
        div()
            .flex_none()
            .px(px(2.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(2.0))
            .child(
                GhostButton::new("git-commit-copy", &theme, "Copiar hash")
                    .icon(Icon::Copy)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(h1.clone()))
                    }),
            )
            .child(
                GhostButton::new("git-commit-review", &theme, "Diff completo")
                    .icon(Icon::Review)
                    .tooltip("Abrir todos los cambios en una pestaña de revisión")
                    .on_click(move |_, _, cx| m2.update(cx, |m, cx| m.open_commit_review(&h2, cx))),
            )
            .child(
                GhostButton::new("git-commit-checkout", &theme, "Ir a este commit")
                    .disabled(busy)
                    .tooltip("git checkout: deja HEAD separado (pide confirmación)")
                    .on_click(move |_, _, cx| m3.update(cx, |m, cx| m.checkout_commit(&h3, cx))),
            )
            .child(
                GhostButton::new("git-commit-branch", &theme, "Crear rama aquí")
                    .icon(Icon::GitBranch)
                    .disabled(busy)
                    .on_click(move |_, _, cx| {
                        this.update(cx, |p, cx| {
                            p.commit_branch_open = !p.commit_branch_open;
                            cx.notify();
                        })
                    }),
            )
            .child(
                GhostButton::new("git-commit-explain", &theme, "Explicar")
                    .icon(Icon::Agents)
                    .tooltip("Enviar el commit a un agente para que lo explique")
                    .on_click(move |_, _, cx| {
                        m4.update(cx, |m, cx| m.explain_commit(&h4, cx));
                    }),
            )
            .child(
                GhostButton::new("git-commit-agent-review", &theme, "Revisar")
                    .icon(Icon::Review)
                    .tooltip("Pedir a un agente que revise este commit")
                    .on_click(move |_, _, cx| {
                        m5.update(cx, |m, cx| m.review_commit(&h5, cx));
                    }),
            )
            .child(
                GhostButton::new("git-commit-mention", &theme, "Mencionar")
                    .icon(Icon::Send)
                    .tooltip("Poner el commit en el compositor del chat sin enviarlo")
                    .on_click(move |_, _, cx| {
                        m6.update(cx, |m, cx| m.mention_commit(&h6, &summary, cx));
                    }),
            )
            .into_any_element()
    }

    fn commit_branch_form(&mut self, d: &CommitDetail, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let name = self.commit_branch.read(cx).text().trim().to_string();
        let problem = if name.is_empty() {
            None
        } else {
            git_svc::valid_branch_name(&name).err()
        };
        let ready = !name.is_empty() && problem.is_none();
        let model = self.model.clone();
        let hash = d.entry.hash.clone();
        let this = cx.entity();
        div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .w_full()
                    .child(self.input_box_plain(&self.commit_branch, cx)),
            )
            .when_some(problem, |d, p| d.child(muted_text(&theme, p)))
            .child(
                div().flex().flex_row().gap(px(4.0)).child(
                    ui_kit::Button::tonal(
                        "git-commit-branch-go",
                        &theme,
                        format!("Crear {} aquí", truncate_end(&name, 24)),
                    )
                    .disabled(!ready)
                    .on_click(move |_, _, cx| {
                        model.update(cx, |m, cx| m.create_branch(&name, Some(&hash), cx));
                        this.update(cx, |p, cx| {
                            p.commit_branch_open = false;
                            cx.notify();
                        });
                    }),
                ),
            )
            .into_any_element()
    }

    fn commit_files(&mut self, d: &CommitDetail, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let hash = d.entry.hash.clone();
        let (a, r) = d.totals();
        let diff = self.model.read(cx).diff().cloned();
        let compact = self.is_compact();
        let budget = super::path_budget(
            self.width() * if self.split() { 0.5 } else { 1.0 } - 40.0,
            compact,
        );
        let limit = if self.show_all_files {
            d.files.len()
        } else {
            FILES_LIMIT
        };
        let rows = file_rows_of(&d.files, limit);
        let mut out: Vec<AnyElement> = Vec::new();
        out.push(
            div()
                .flex_none()
                .px(px(4.0))
                .pt(px(4.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(theme.typography.ui_size_sm))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.colors.muted)
                        .child(plural(d.files.len(), "archivo", "archivos")),
                )
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(theme.typography.mono_family)
                        .text_size(px(theme.typography.ui_size_xs))
                        .flex()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_color(theme.colors.success)
                                .child(format!("+{a}")),
                        )
                        .child(div().text_color(theme.colors.error).child(format!("−{r}"))),
                )
                .into_any_element(),
        );
        if d.files.is_empty() {
            out.push(
                muted_text(&theme, "Commit sin archivos (vacío o solo fusión)").into_any_element(),
            );
        }
        for (f, row) in d.files.iter().zip(rows) {
            let target = DiffTarget::commit(&hash, f);
            let selected = diff.as_ref().is_some_and(|x| x.target == target);
            let (m1, t1) = (self.model.clone(), target.clone());
            let (m2, t2) = (self.model.clone(), target.clone());
            let open = icon_action(
                SharedString::from(format!("cf-open-{}", row.text)),
                &theme,
                Icon::ArrowUpRight,
                "Abrir el archivo en esta versión",
                move |_, _, cx| {
                    let (path, rev) = open_spec(&t2);
                    if let Some(rev) = rev {
                        m2.update(cx, |m, cx| m.open_file_at(rev, path, None, cx));
                    }
                },
            )
            .into_any_element();
            let rowmenu = self.row_menus.get(format!("cf-{hash}-{}", row.text));
            let mut menu_items = commit_file_menu_items(&self.model, &target, &row.path);
            menu_items.push(MenuItem::separator());
            menu_items.extend(self.gitignore_items(&row.path, cx));
            let open = div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .child(open)
                .child(hover_only(
                    rowmenu.more_button(format!("cf-{hash}-{}", row.text), &theme),
                    "git-file-row",
                ))
                .into_any_element();
            let ctx_id = SharedString::from(format!("git-cf-ctx-{hash}-{}", row.text));
            let row_el = file_row(
                &theme,
                SharedString::from(format!("cf-{}", row.text)),
                &row,
                selected,
                compact,
                budget,
                move |_, _, cx| m1.update(cx, |m, cx| m.toggle_diff(t1.clone(), cx)),
                Some(open),
            );
            out.push(
                ContextMenu::new(ctx_id, &theme)
                    .handle(rowmenu.handle())
                    .fill(true)
                    .items(menu_items)
                    .target(row_el)
                    .into_any_element(),
            );
            if selected && let Some(slot) = &diff {
                out.push(diff_card(&theme, slot, compact, &self.model));
            }
        }
        if d.files.len() > limit {
            let this = cx.entity();
            out.push(
                div()
                    .pl(px(6.0))
                    .flex_none()
                    .child(
                        GhostButton::new(
                            "git-commit-all-files",
                            &theme,
                            format!("Mostrar los {} archivos", d.files.len()),
                        )
                        .on_click(move |_, _, cx| {
                            this.update(cx, |p, cx| {
                                p.show_all_files = true;
                                cx.notify();
                            })
                        }),
                    )
                    .into_any_element(),
            );
        }
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .children(out)
            .into_any_element()
    }

    // ----- branches ------------------------------------------------------------------------

    pub(super) fn branches_view(
        &mut self,
        data: &GitData,
        window: &Window,
        cx: &mut gpui::Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        self.model.update(cx, |m, cx| m.ensure_branches(cx));
        if self.cmp_pick.is_some() {
            return self.cmp_picker_view(window, cx);
        }
        if let Some(c) = self.model.read(cx).branches().compare.clone() {
            return self.compare_view(&c, cx);
        }
        let current = data.status.branch.clone();
        let (fetch, list, selected) = {
            let b = self.model.read(cx).branches();
            (b.fetch.clone(), b.list.clone(), b.selected.clone())
        };
        let this = cx.entity();
        let this_cmp = cx.entity();
        let m_reload = self.model.clone();
        let toolbar = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(div().flex_1().min_w_0().child(self.input_box(
                &self.branch_filter,
                false,
                window,
                cx,
            )))
            .child(
                Pill::compact("git-branch-cmp-open", &theme)
                    .label("Comparar…")
                    .icon(Icon::GitBranch)
                    .tooltip("Comparar dos ramas, tags o commits")
                    .on_click(move |_, _, cx| {
                        this_cmp.update(cx, |p, cx| p.open_compare_picker(cx))
                    }),
            )
            .child(
                Pill::compact("git-branch-new", &theme)
                    .icon(Icon::Plus)
                    .label("Nueva")
                    .active(self.branch_new_open)
                    .tooltip("Crear una rama desde HEAD")
                    .on_click({
                        move |_, _, cx| {
                            this.update(cx, |p, cx| {
                                p.branch_new_open = !p.branch_new_open;
                                cx.notify();
                            })
                        }
                    }),
            )
            .child(icon_action(
                "git-branch-reload",
                &theme,
                Icon::Update,
                "Actualizar",
                move |_, _, cx| m_reload.update(cx, |m, cx| m.reload_branches(cx)),
            ));
        let mut col = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(toolbar);
        if self.branch_new_open {
            col = col.child(self.new_branch_form(cx));
        }
        let filter = self.branch_filter.read(cx).text().trim().to_lowercase();
        let shown: Vec<Branch> = list
            .iter()
            .filter(|b| filter.is_empty() || b.name.to_lowercase().contains(&filter))
            .cloned()
            .collect();
        match fetch {
            Fetch::Failed(e) => {
                return col
                    .child(empty_state(&theme, "No se pudieron leer las ramas", &e))
                    .into_any_element();
            }
            Fetch::NotLoaded | Fetch::Loading if list.is_empty() => {
                return col
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Spinner::new(theme.colors.accent)),
                    )
                    .into_any_element();
            }
            _ => {}
        }
        if let Some(name) = &selected
            && let Some(b) = list.iter().find(|b| &b.name == name)
        {
            col = col.child(self.branch_actions(b, current.as_deref(), cx));
        }
        if shown.is_empty() {
            return col
                .child(empty_state(&theme, "Sin ramas", "Ninguna rama coincide."))
                .into_any_element();
        }
        let now = unix_secs(SystemTime::now());
        let model = self.model.clone();
        let t = theme;
        let budget = (((self.width() - 70.0) / 6.6) as usize).clamp(14, 100);
        let sel = selected.clone();
        let menus = self.row_menus.clone();
        let rows = VirtualList::new("git-branches", shown.len(), ROW_H, move |range, _, _| {
            range
                .filter_map(|i| shown.get(i))
                .map(|b| {
                    branch_row(
                        &t,
                        b,
                        sel.as_deref() == Some(b.name.as_str()),
                        budget,
                        now,
                        &model,
                        &menus,
                    )
                })
                .collect()
        })
        .theme(&theme)
        .w_full()
        .flex_1()
        .min_h_0()
        .track_scroll(self.branches_scroll.clone())
        .has_more(false)
        .end_label("");
        col.child(rows).into_any_element()
    }

    fn new_branch_form(&mut self, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let name = self.new_branch.read(cx).text().trim().to_string();
        let problem = if name.is_empty() {
            None
        } else {
            git_svc::valid_branch_name(&name).err()
        };
        let ready = !name.is_empty() && problem.is_none();
        let model = self.model.clone();
        let this = cx.entity();
        div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .w_full()
                    .child(self.input_box_plain(&self.new_branch, cx)),
            )
            .when_some(problem, |d, p| d.child(muted_text(&theme, p)))
            .child(
                ui_kit::Button::tonal(
                    "git-branch-create",
                    &theme,
                    format!("Crear {} desde HEAD", truncate_end(&name, 24)),
                )
                .disabled(!ready)
                .on_click(move |_, _, cx| {
                    model.update(cx, |m, cx| m.create_branch(&name, None, cx));
                    this.update(cx, |p, cx| {
                        p.branch_new_open = false;
                        cx.notify();
                    });
                }),
            )
            .into_any_element()
    }

    fn branch_actions(
        &mut self,
        b: &Branch,
        current: Option<&str>,
        cx: &mut gpui::Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let busy = self.model.read(cx).gate().is_busy();
        let (m1, m2, m3) = (self.model.clone(), self.model.clone(), self.model.clone());
        let (b1, name2, name3) = (b.clone(), b.name.clone(), b.name.clone());
        let base = current.unwrap_or("HEAD").to_string();
        let same = current == Some(b.name.as_str());
        let mode = self.compare_mode;
        div()
            .flex_none()
            .w_full()
            .p(px(6.0))
            .rounded(px(Radius::CONTROL))
            .bg(theme.colors.surface_2)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .px(px(4.0))
                    .text_size(px(theme.typography.ui_size_sm))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.text)
                    .child(truncate_end(&b.name, 48)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(2.0))
                    .child(
                        GhostButton::new("git-branch-switch", &theme, "Cambiar")
                            .disabled(b.current || busy)
                            .tooltip("git switch (pide confirmación)")
                            .on_click(move |_, _, cx| {
                                m1.update(cx, |m, cx| m.switch_to_branch(&b1, cx))
                            }),
                    )
                    .child(
                        GhostButton::new(
                            "git-branch-cmp",
                            &theme,
                            format!("Comparar con {}", truncate_end(&base, 18)),
                        )
                        .disabled(same)
                        .on_click(move |_, _, cx| {
                            m2.update(cx, |m, cx| m.compare(&base, Some(&name2), mode, cx))
                        }),
                    )
                    .child(
                        GhostButton::new(
                            "git-branch-wt",
                            &theme,
                            "Comparar con el árbol de trabajo",
                        )
                        .on_click(move |_, _, cx| {
                            m3.update(cx, |m, cx| m.compare(&name3, None, mode, cx))
                        }),
                    ),
            )
            .into_any_element()
    }

    /// The reference picker: A is the base, B what is compared (or the working tree).
    fn cmp_picker_view(&mut self, window: &Window, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let Some(pick) = self.cmp_pick else {
            return empty_state(&theme, "Comparar", "");
        };
        let a = self.cmp_a.read(cx).text().to_string();
        let b = self.cmp_b.read(cx).text().to_string();
        let active = if pick.side_a { a.clone() } else { b.clone() };
        let filter = active.trim().to_lowercase();
        let mut cands = self.compare_candidates(cx);
        if !filter.is_empty() {
            cands.retain(|x| {
                x.label.to_lowercase().contains(&filter) || x.rev.to_lowercase().contains(&filter)
            });
        }
        let ready = !a.trim().is_empty() && !b.trim().is_empty();
        let this = cx.entity();
        let t_swap = cx.entity();
        let t_a = cx.entity();
        let t_b = cx.entity();
        let t_run = cx.entity();
        let t_cancel = cx.entity();
        let (fa, fb) = (self.cmp_a.clone(), self.cmp_b.clone());
        let swap = {
            let (fa, fb) = (fa.clone(), fb.clone());
            move |_: &ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                let ta = fa.read(cx).text().to_string();
                let tb = fb.read(cx).text().to_string();
                fa.update(cx, |f, cx| f.set_text(&tb, cx));
                fb.update(cx, |f, cx| f.set_text(&ta, cx));
                t_swap.update(cx, |p, cx| {
                    if let Some(p) = p.cmp_pick.as_mut() {
                        p.side_a = true;
                    }
                    cx.notify();
                });
            }
        };
        let mut col = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .px(px(4.0))
                    .text_size(px(theme.typography.ui_size_lg))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text)
                    .child("Comparar dos referencias"),
            )
            .child(
                div()
                    .px(px(4.0))
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child("A es la base. B es lo que se compara (una rama, un tag, un commit o el árbol de trabajo)."),
            );
        let field = |label: &'static str,
                     field: &Entity<TextField>,
                     side_a: bool,
                     this: &Entity<GitPanel>| {
            let theme = self.ctx.theme;
            let t = this.clone();
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            Pill::compact(SharedString::from(format!("git-cmp-side-{label}")), &theme)
                                .label(label)
                                .active(if side_a { pick.side_a } else { !pick.side_a })
                                .tooltip("Las sugerencias rellenan este lado")
                                .on_click(move |_, _, cx| {
                                    t.update(cx, |p, cx| {
                                        if let Some(p) = p.cmp_pick.as_mut() {
                                            p.side_a = side_a;
                                        }
                                        cx.notify();
                                    })
                                }),
                        ),
                )
                .child(div().w_full().child(self.input_box(field, false, window, cx)))
        };
        col = col.child(
            div()
                .flex_none()
                .w_full()
                .flex()
                .flex_row()
                .items_end()
                .gap(px(6.0))
                .child(field("A", &self.cmp_a, true, &t_a))
                .child(
                    GhostButton::new("git-cmp-pick-swap", &theme, "⇄")
                        .tooltip("Invertir A y B")
                        .on_click(swap),
                )
                .child(field("B", &self.cmp_b, false, &t_b)),
        );
        col = col.child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    ui_kit::Button::tonal("git-cmp-pick-run", &theme, "Comparar")
                        .disabled(!ready)
                        .on_click(move |_, _, cx| {
                            t_run.update(cx, |p, cx| p.run_compare_pick(cx))
                        }),
                )
                .child(
                    GhostButton::new("git-cmp-pick-cancel", &theme, "Cancelar").on_click(
                        move |_, _, cx| {
                            t_cancel.update(cx, |p, cx| {
                                p.cmp_pick = None;
                                cx.notify();
                            })
                        },
                    ),
                )
                .child(
                    div()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(if pick.side_a {
                            "Sugerencias para A"
                        } else {
                            "Sugerencias para B"
                        }),
                ),
        );
        let mut list = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(1.0));
        if cands.is_empty() {
            list = list.child(muted_text(&theme, "Ninguna referencia coincide."));
        }
        let side_a = pick.side_a;
        let row_bg = c.surface_2;
        for (i, cand) in cands.iter().take(40).enumerate() {
            let row_model = this.clone();
            let fa = fa.clone();
            let fb = fb.clone();
            let rev = cand.rev.clone();
            let label = cand.label.clone();
            let hint = cand.hint;
            list = list.child(
                div()
                    .id(SharedString::from(format!("git-cmp-cand-{i}")))
                    .w_full()
                    .px(px(8.0))
                    .py(px(5.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(Radius::CONTROL))
                    .cursor_pointer()
                    .hover(move |s| s.bg(row_bg))
                    .on_click(move |_, _, cx| {
                        let field = if side_a { &fa } else { &fb };
                        field.update(cx, |f, cx| f.set_text(&rev, cx));
                        row_model.update(cx, |p, cx| {
                            if let Some(p) = p.cmp_pick.as_mut() {
                                p.side_a = !side_a;
                            }
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_md))
                            .text_color(theme.colors.text)
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(theme.colors.muted)
                            .child(hint),
                    ),
            );
        }
        let scroll = self.scroll_handle("git-cmp-pick");
        col = col.child(
            ScrollArea::new("git-cmp-pick", &theme)
                .flex_1()
                .min_h_0()
                .w_full()
                .track_scroll(scroll)
                .child(list),
        );
        col.into_any_element()
    }

    /// References the picker offers: HEAD, the working tree, branches, tags and recent commits.
    fn compare_candidates(&self, cx: &gpui::App) -> Vec<CmpCandidate> {
        let m = self.model.read(cx);
        let mut out = vec![
            CmpCandidate {
                label: "HEAD".into(),
                rev: "HEAD".into(),
                hint: "punta actual",
            },
            CmpCandidate {
                label: WORKTREE.into(),
                rev: WORKTREE.into(),
                hint: "cambios sin commitear",
            },
        ];
        for b in m.branches().list.iter() {
            out.push(CmpCandidate {
                label: b.name.clone(),
                rev: b.name.clone(),
                hint: if b.remote { "rama remota" } else { "rama" },
            });
        }
        for t in m.branches().tags.iter() {
            out.push(CmpCandidate {
                label: t.name.clone(),
                rev: t.name.clone(),
                hint: "tag",
            });
        }
        for e in m.history().entries.iter().take(40) {
            out.push(CmpCandidate {
                label: format!("{} {}", e.short_hash, truncate_end(&e.subject, 48)),
                rev: e.hash.clone(),
                hint: "commit reciente",
            });
        }
        let mut seen = std::collections::HashSet::new();
        out.retain(|c| seen.insert(c.rev.clone()));
        out
    }

    fn compare_view(&mut self, c: &CompareView, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let col_ = theme.colors;
        let compare_scroll = self.scroll_handle("git-compare");
        let mut col = ScrollArea::new("git-compare", &theme)
            .flex_1()
            .min_h_0()
            .w_full()
            .track_scroll(compare_scroll)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .pb(px(8.0));
        let model = self.model.clone();
        col = col.child(
            div().flex_none().flex().flex_row().child(
                GhostButton::new("git-compare-back", &theme, "‹ Ramas")
                    .on_click(move |_, _, cx| model.update(cx, |m, cx| m.close_compare(cx))),
            ),
        );
        let target_label = c
            .target
            .clone()
            .unwrap_or_else(|| "árbol de trabajo".into());
        col = col.child(
            div()
                .px(px(4.0))
                .text_size(px(theme.typography.ui_size_lg))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(col_.text)
                .child(format!(
                    "{} ↔ {}",
                    truncate_end(&c.base, 30),
                    truncate_end(&target_label, 30)
                )),
        );
        // Mode, swap, open in review.
        let (mm, ms, mr) = (self.model.clone(), self.model.clone(), self.model.clone());
        let (mm2, mode) = (self.model.clone(), c.mode);
        let has_target = c.target.is_some();
        col = col.child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(4.0))
                .child(
                    Pill::compact("git-cmp-mb", &theme)
                        .label("Cambios de la rama")
                        .tooltip("Lo que la rama cambió desde que salió de la otra (como un pull request)")
                        .active(mode == CompareMode::MergeBase)
                        .on_click(move |_, _, cx| {
                            mm.update(cx, |m, cx| m.set_compare_mode(CompareMode::MergeBase, cx))
                        }),
                )
                .child(
                    Pill::compact("git-cmp-direct", &theme)
                        .label("Diferencia directa")
                        .tooltip("Las dos puntas tal como están")
                        .active(mode == CompareMode::Direct)
                        .on_click(move |_, _, cx| {
                            mm2.update(cx, |m, cx| m.set_compare_mode(CompareMode::Direct, cx))
                        }),
                )
                .when(has_target, |d| {
                    d.child(
                        GhostButton::new("git-cmp-swap", &theme, "Invertir")
                            .on_click(move |_, _, cx| ms.update(cx, |m, cx| m.swap_compare(cx))),
                    )
                })
                .child(
                    GhostButton::new("git-cmp-review", &theme, "Abrir en revisión")
                        .icon(Icon::Review)
                        .on_click(move |_, _, cx| {
                            mr.update(cx, |m, cx| m.open_compare_review(cx))
                        }),
                ),
        );
        match &c.state {
            CompareState::Loading => col
                .child(muted_text(&theme, "Comparando…"))
                .into_any_element(),
            CompareState::Failed(e) => col
                .child(muted_text(&theme, format!("No se pudo comparar: {e}")))
                .into_any_element(),
            CompareState::Ready(cmp) => {
                let cmp = cmp.clone();
                col.child(self.compare_body(&cmp, cx)).into_any_element()
            }
        }
    }

    fn compare_body(&mut self, cmp: &Comparison, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let (a, r) = cmp.totals();
        let diff = self.model.read(cx).diff().cloned();
        let compact = self.is_compact();
        let budget = super::path_budget(self.width() - 40.0, compact);
        let mut out: Vec<AnyElement> = Vec::new();
        let ahead_label = cmp.target.as_deref().unwrap_or("el árbol de trabajo");
        let mut summary = format!(
            "{} adelante / {} atrás desde la base común",
            cmp.ahead, cmp.behind
        );
        summary.push_str(&format!(
            " · {ahead_label} sobre {}",
            truncate_end(&cmp.base, 24)
        ));
        out.push(
            div()
                .px(px(4.0))
                .text_size(px(theme.typography.ui_size_sm))
                .text_color(c.muted)
                .child(summary)
                .into_any_element(),
        );
        out.push(
            div()
                .px(px(4.0))
                .pt(px(2.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(theme.typography.ui_size_sm))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.muted)
                        .child(plural(cmp.files_total, "archivo", "archivos")),
                )
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(theme.typography.mono_family)
                        .text_size(px(theme.typography.ui_size_xs))
                        .flex()
                        .gap(px(6.0))
                        .child(div().text_color(c.success).child(format!("+{a}")))
                        .child(div().text_color(c.error).child(format!("−{r}"))),
                )
                .when_some(cmp.merge_base.clone(), |d, mb| {
                    d.child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.muted)
                            .child(format!("base común {}", short(&mb))),
                    )
                })
                .into_any_element(),
        );
        if cmp.files.is_empty() {
            out.push(muted_text(&theme, "Sin diferencias de archivos").into_any_element());
        }
        let rows = file_rows_of(&cmp.files, FILES_LIMIT);
        for (f, row) in cmp.files.iter().zip(rows) {
            let target = DiffTarget::compare(&cmp.base, cmp.target.as_deref(), cmp.mode, f);
            let selected = diff.as_ref().is_some_and(|x| x.target == target);
            let (m1, t1) = (self.model.clone(), target.clone());
            let (m2, t2) = (self.model.clone(), target.clone());
            let open = icon_action(
                SharedString::from(format!("cmpf-open-{}", row.text)),
                &theme,
                Icon::ArrowUpRight,
                "Abrir el archivo",
                move |_, _, cx| {
                    let (path, rev) = open_spec(&t2);
                    match rev {
                        Some(rev) => m2.update(cx, |m, cx| m.open_file_at(rev, path, None, cx)),
                        None => m2.update(cx, |m, cx| m.open_file(&path, None, cx)),
                    }
                },
            )
            .into_any_element();
            out.push(
                file_row(
                    &theme,
                    SharedString::from(format!("cmpf-{}", row.text)),
                    &row,
                    selected,
                    compact,
                    budget,
                    move |_, _, cx| m1.update(cx, |m, cx| m.toggle_diff(t1.clone(), cx)),
                    Some(open),
                )
                .into_any_element(),
            );
            if selected && let Some(slot) = &diff {
                out.push(diff_card(&theme, slot, compact, &self.model));
            }
        }
        if cmp.files_total > cmp.files.len() {
            out.push(
                muted_text(
                    &theme,
                    format!(
                        "… y {} archivos más (se listan {})",
                        cmp.files_total - cmp.files.len(),
                        cmp.files.len()
                    ),
                )
                .into_any_element(),
            );
        }
        let target_name = cmp
            .target
            .clone()
            .unwrap_or_else(|| "HEAD".into());
        out.extend(self.compare_commit_rows(
            &cmp.commits_b,
            format!(
                "Solo en {} ({} de {})",
                truncate_end(&target_name, 24),
                cmp.commits_b.len(),
                cmp.ahead
            ),
            cx,
        ));
        out.extend(self.compare_commit_rows(
            &cmp.commits_a,
            format!(
                "Solo en {} ({} de {})",
                truncate_end(&cmp.base, 24),
                cmp.commits_a.len(),
                cmp.behind
            ),
            cx,
        ));
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .children(out)
            .into_any_element()
    }

    /// The unique commits of one side of a comparison; `heading` already carries the counts.
    fn compare_commit_rows(
        &mut self,
        entries: &[LogEntry],
        heading: String,
        cx: &mut gpui::Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        if entries.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<AnyElement> = vec![
            div()
                .px(px(4.0))
                .pt(px(8.0))
                .text_size(px(theme.typography.ui_size_sm))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.muted)
                .child(heading)
                .into_any_element(),
        ];
        let now = unix_secs(SystemTime::now());
        for e in entries.iter().take(COMPARE_ROWS) {
            let model = self.model.clone();
            let hash = e.hash.clone();
            let this = cx.entity();
            out.push(
                div()
                    .id(SharedString::from(format!("cmpc-{}", e.short_hash)))
                    .w_full()
                    .h(px(28.0))
                    .flex_none()
                    .px(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(Radius::CONTROL))
                    .cursor_pointer()
                    .hover(move |s| s.bg(c.surface_2))
                    .tooltip(Tooltip::text(&theme, "Ver este commit en el historial"))
                    .on_click(move |_, _, cx| {
                        model.update(cx, |m, cx| m.select_commit(&hash, cx));
                        this.update(cx, |p, cx| p.open_explorer(Tab::History, cx));
                    })
                    .child(
                        div()
                            .flex_none()
                            .font_family(theme.typography.mono_family)
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.muted)
                            .child(e.short_hash.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_md))
                            .text_color(c.text)
                            .child(e.subject.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.muted)
                            .child(relative_time(e.timestamp, now)),
                    )
                    .into_any_element(),
            );
        }
        if entries.len() > COMPARE_ROWS {
            out.push(
                muted_text(
                    &theme,
                    format!("… y {} más", entries.len() - COMPARE_ROWS),
                )
                .into_any_element(),
            );
        }
        out
    }

    /// A text field inside the tone box, same look as the commit box fields.
    fn input_box_plain(&self, field: &Entity<ui_kit::TextField>, _cx: &App) -> gpui::Div {
        let c = self.ctx.theme.colors;
        div()
            .w_full()
            .px(px(10.0))
            .h(px(32.0))
            .flex()
            .items_center()
            .rounded(px(Radius::PILL))
            .bg(c.surface_3)
            .border_1()
            .border_color(c.surface_3)
            .child(field.clone())
    }

    pub(super) fn hist_search_event(&mut self, ev: &TextFieldEvent, cx: &mut gpui::Context<Self>) {
        match ev {
            TextFieldEvent::Changed => {
                // Typing waits a moment so a word costs one `git log`, not one per key.
                self.hist_debounce = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(300))
                        .await;
                    let _ = this.update(cx, |p, cx| p.apply_history_query(cx));
                }));
                cx.notify();
            }
            TextFieldEvent::Submit => {
                self.hist_debounce = None;
                self.apply_history_query(cx);
            }
            TextFieldEvent::Cancel => {
                self.hist_search.update(cx, |f, cx| f.set_text("", cx));
            }
            _ => {}
        }
    }

    fn apply_history_query(&mut self, cx: &mut gpui::Context<Self>) {
        let q = self.hist_search.read(cx).text().to_string();
        self.model.update(cx, |m, cx| m.set_history_query(&q, cx));
    }
}

/// Path and revision "Abrir el archivo en esta versión" uses for a row's diff target (a deleted
/// file comes from the side that still had it).
fn open_spec(target: &DiffTarget) -> (std::path::PathBuf, Option<String>) {
    let rev = revision_to_open(target);
    let path = match target {
        DiffTarget::Commit {
            old_path: Some(o),
            status: CommitFileStatus::Deleted,
            ..
        }
        | DiffTarget::Compare {
            old_path: Some(o),
            status: CommitFileStatus::Deleted,
            ..
        } => o.clone(),
        other => other.path().to_path_buf(),
    };
    (path, rev)
}

#[allow(clippy::too_many_arguments)] // every argument is a distinct paint input of one row
fn commit_row(
    theme: &Theme,
    e: &LogEntry,
    graph: Option<GraphRow>,
    cols: usize,
    selected: bool,
    marked: bool,
    budget: usize,
    now: i64,
    model: &Entity<GitModel>,
    menus: &RowMenus,
) -> AnyElement {
    let c = theme.colors;
    let (hash_sel, hash_mark) = (e.hash.clone(), e.hash.clone());
    let menu = menus.get(format!("commit-{}", e.hash));
    let items = commit_menu_items(model, e);
    let model = model.clone();
    let lane = graph
        .as_ref()
        .map(|g| lane_colors(theme)[g.color % COLORS]);
    let refs: Vec<AnyElement> = e
        .refs
        .iter()
        .take(3)
        .map(|r| ref_pill(theme, r, lane))
        .chain((e.refs.len() > 3).then(|| {
            div()
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(c.muted)
                .child(format!("+{}", e.refs.len() - 3))
                .into_any_element()
        }))
        .collect();
    let sub = format!(
        "{} · {} · {}",
        e.short_hash,
        truncate_end(&e.author, 22),
        relative_time(e.timestamp, now)
    );
    let row = div()
        .id(SharedString::from(format!("commit-{}", e.hash)))
        .group("git-commit-row")
        .debug_selector({
            let sel = format!("git-commit-row-{}", e.hash);
            move || sel
        })
        .w_full()
        .h_full()
        .px(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(Radius::CONTROL))
        .cursor_pointer()
        .when(selected, |d| d.bg(c.surface_3))
        .when(marked, |d| d.border_1().border_color(c.accent))
        .when(!selected && !marked, |d| d.hover(move |s| s.bg(c.surface_2)))
        .tooltip(Tooltip::text(theme, format!("{}\n{}", e.hash, e.subject)))
        .on_click(move |ev: &ClickEvent, _, cx| {
            if ev.modifiers().control {
                model.update(cx, |m, cx| m.toggle_marked(&hash_mark, cx));
            } else {
                model.update(cx, |m, cx| m.select_commit(&hash_sel, cx));
            }
        })
        .when_some(graph, |d, g| d.child(graph_cell(theme, g, cols, ROW_H)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(theme.typography.ui_size_md))
                                .text_color(c.text)
                                .child(truncate_end(&e.subject, budget)),
                        )
                        .children(refs),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(sub),
                ),
        )
        .child(hover_only(
            menu.more_button(format!("commit-{}", e.hash), theme),
            "git-commit-row",
        ));
    ContextMenu::new(format!("git-commit-ctx-{}", e.hash), theme)
        .handle(menu.handle())
        .fill(true)
        .items(items)
        .target(row)
        .into_any_element()
}

/// The right-click / "..." actions of a commit row.
fn commit_menu_items(model: &Entity<GitModel>, e: &LogEntry) -> Vec<MenuItem> {
    let action =
        |id: &'static str, label: &'static str, icon: Icon| MenuItem::action(id, label).icon(icon);
    let (hash, summary) = (e.hash.clone(), e.subject.clone());
    let on = |f: fn(&mut GitModel, &str, &str, &mut gpui::Context<GitModel>)| {
        let (model, hash, summary) = (model.clone(), hash.clone(), summary.clone());
        move |_: &mut Window, cx: &mut App| {
            model.update(cx, |m, cx| f(m, &hash, &summary, cx));
        }
    };
    vec![
        action("git-commit-ctx-open", "Ver el commit", Icon::ArrowUpRight)
            .on_select(on(|m, h, _, cx| m.select_commit(h, cx))),
        action("git-commit-ctx-review", "Abrir en revisión", Icon::Review)
            .on_select(on(|m, h, _, cx| m.open_commit_review(h, cx))),
        MenuItem::separator(),
        action(
            "git-commit-ctx-cmp-head",
            "Comparar con HEAD",
            Icon::GitBranch,
        )
        .on_select(on(|m, h, _, cx| {
            m.compare(h, Some("HEAD"), CompareMode::MergeBase, cx)
        })),
        action(
            "git-commit-ctx-cmp-wt",
            "Comparar con el árbol de trabajo",
            Icon::Files,
        )
        .on_select(on(|m, h, _, cx| m.compare(h, None, CompareMode::MergeBase, cx))),
        MenuItem::separator(),
        action(
            "git-commit-ctx-explain",
            "Explicar con agente",
            Icon::Agents,
        )
        .on_select(on(|m, h, _, cx| m.explain_commit(h, cx))),
        action(
            "git-commit-ctx-agent-review",
            "Revisar con agente",
            Icon::Review,
        )
        .on_select(on(|m, h, _, cx| m.review_commit(h, cx))),
        action("git-commit-ctx-mention", "Mencionar en el chat", Icon::Send)
            .on_select(on(|m, h, s, cx| m.mention_commit(h, s, cx))),
        MenuItem::separator(),
        action("git-commit-ctx-copy", "Copiar hash", Icon::Copy).on_select({
            let hash = hash.clone();
            move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(hash.clone()))
        }),
        action(
            "git-commit-ctx-checkout",
            "Ir a este commit",
            Icon::GitBranch,
        )
        .on_select(on(|m, h, _, cx| m.checkout_commit(h, cx))),
    ]
}

/// The right-click / "..." actions of a file of a commit (before the .gitignore ones).
fn commit_file_menu_items(
    model: &Entity<GitModel>,
    target: &DiffTarget,
    path: &std::path::Path,
) -> Vec<MenuItem> {
    let (m1, m2) = (model.clone(), model.clone());
    let (t1, t2) = (target.clone(), target.clone());
    let text = path.display().to_string();
    vec![
        MenuItem::action("git-cf-ctx-diff", "Ver el diff")
            .icon(Icon::Files)
            .on_select(move |_, cx| m1.update(cx, |m, cx| m.toggle_diff(t1.clone(), cx))),
        MenuItem::action("git-cf-ctx-open", "Abrir el archivo en esta versión")
            .icon(Icon::ArrowUpRight)
            .on_select(move |_, cx| {
                let (path, rev) = open_spec(&t2);
                if let Some(rev) = rev {
                    m2.update(cx, |m, cx| m.open_file_at(rev, path, None, cx));
                }
            }),
        MenuItem::action("git-cf-ctx-copy", "Copiar ruta")
            .icon(Icon::Copy)
            .on_select(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))),
    ]
}

/// The right-click / "..." actions of a branch row.
fn branch_menu_items(model: &Entity<GitModel>, b: &Branch) -> Vec<MenuItem> {
    let (m1, m2, m3) = (model.clone(), model.clone(), model.clone());
    let n1 = b.name.clone();
    let branch = b.clone();
    let (cmp_current, current_name) = (b.name.clone(), b.name.clone());
    vec![
        MenuItem::action("git-branch-ctx-open", "Ver la rama")
            .icon(Icon::ArrowUpRight)
            .on_select(move |_, cx| m1.update(cx, |m, cx| m.select_branch(&n1, cx))),
        MenuItem::action("git-branch-ctx-switch", "Cambiar a esta rama")
            .icon(Icon::GitBranch)
            .disabled(b.current)
            .on_select(move |_, cx| m2.update(cx, |m, cx| m.switch_to_branch(&branch, cx))),
        MenuItem::action("git-branch-ctx-cmp", "Comparar con la actual")
            .icon(Icon::GitBranch)
            .disabled(b.current)
            .on_select(move |_, cx| {
                m3.update(cx, |m, cx| m.compare_branch_with_current(&cmp_current, cx))
            }),
        MenuItem::separator(),
        MenuItem::action("git-branch-ctx-copy", "Copiar nombre")
            .icon(Icon::Copy)
            .on_select(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(current_name.clone()))),
    ]
}

fn branch_row(
    theme: &Theme,
    b: &Branch,
    selected: bool,
    budget: usize,
    now: i64,
    model: &Entity<GitModel>,
    menus: &RowMenus,
) -> AnyElement {
    let c = theme.colors;
    let name = b.name.clone();
    let menu = menus.get(format!("branch-{}", b.name));
    let items = branch_menu_items(model, b);
    let model = model.clone();
    let mut badges: Vec<AnyElement> = Vec::new();
    if b.current {
        badges.push(ref_pill(
            theme,
            &RefLabel {
                name: "actual".into(),
                kind: RefKind::Local,
                current: true,
            },
            None,
        ));
    }
    if b.ahead > 0 || b.behind > 0 {
        let mut s = String::new();
        if b.ahead > 0 {
            s.push_str(&format!("↑{}", b.ahead));
        }
        if b.behind > 0 {
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(&format!("↓{}", b.behind));
        }
        badges.push(
            div()
                .flex_none()
                .font_family(theme.typography.mono_family)
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(c.muted)
                .child(s)
                .into_any_element(),
        );
    }
    if b.gone {
        badges.push(
            div()
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(c.warning)
                .child("upstream eliminado")
                .into_any_element(),
        );
    }
    let sub = format!(
        "{} · {} · {}",
        b.short_hash,
        truncate_end(&b.subject, 40),
        relative_time(b.timestamp, now)
    );
    let row = div()
        .id(SharedString::from(format!("branch-{}", b.name)))
        .group("git-branch-row")
        .debug_selector({
            let sel = format!("git-branch-row-{}", b.name);
            move || sel
        })
        .w_full()
        .h_full()
        .px(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .rounded(px(Radius::CONTROL))
        .cursor_pointer()
        .when(selected, |d| d.bg(c.surface_3))
        .when(!selected, |d| d.hover(move |s| s.bg(c.surface_2)))
        .on_click(move |_, _, cx| model.update(cx, |m, cx| m.select_branch(&name, cx)))
        .child(icon(
            if b.remote {
                Icon::Upload
            } else {
                Icon::GitBranch
            },
            16.0,
            if b.current { c.accent } else { c.muted },
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(theme.typography.ui_size_md))
                                .font_weight(if b.current {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(c.text)
                                .child(truncate_end(&b.name, budget)),
                        )
                        .children(badges),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(sub),
                ),
        )
        .child(hover_only(
            menu.more_button(format!("branch-{}", b.name), theme),
            "git-branch-row",
        ));
    ContextMenu::new(format!("git-branch-ctx-{}", b.name), theme)
        .handle(menu.handle())
        .fill(true)
        .items(items)
        .target(row)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::layout;

    fn e(hash: &str, parents: &[&str]) -> LogEntry {
        LogEntry {
            hash: hash.into(),
            short_hash: hash.into(),
            parents: parents.iter().map(|p| (*p).into()).collect(),
            author: String::new(),
            email: String::new(),
            timestamp: 0,
            subject: String::new(),
            refs: Vec::new(),
        }
    }

    #[test]
    fn straight_lane_draws_a_line_through_the_dot() {
        let rows = layout(&[e("b", &["a"]), e("a", &[])]);
        let (segs, dot) = graph_segments(&rows[0], 44.0);
        assert_eq!(dot, (COL_W / 2.0, 22.0));
        // Row 0: nothing above, a line from the dot down.
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].1.last().copied(), Some((COL_W / 2.0, 44.0)));
        // Row 1 (the root): a line from above ending at the dot, none below.
        let (segs, _) = graph_segments(&rows[1], 44.0);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].1[0].1, 0.0);
    }

    #[test]
    fn a_merge_row_draws_diagonals_to_the_other_lane() {
        let rows = layout(&[
            e("m", &["a", "f"]),
            e("f", &["base"]),
            e("a", &["base"]),
            e("base", &[]),
        ]);
        // The merge forks a new lane: a diagonal from the dot to column 1 at the bottom.
        let (segs, _) = graph_segments(&rows[0], 44.0);
        assert!(
            segs.iter()
                .any(|(_, p)| p == &vec![(COL_W / 2.0, 22.0), (COL_W * 1.5, 44.0)])
        );
        // `base` takes lane 0 and the other lane merges into it from above.
        let (segs, _) = graph_segments(&rows[3], 44.0);
        assert!(
            segs.iter()
                .any(|(_, p)| p == &vec![(COL_W * 1.5, 0.0), (COL_W / 2.0, 22.0)])
        );
    }

    #[test]
    fn a_commit_in_a_side_lane_keeps_the_main_lane_passing_through() {
        let rows = layout(&[e("m", &["a", "f"]), e("f", &["base"]), e("a", &["base"])]);
        let (segs, _) = graph_segments(&rows[1], 44.0);
        // Lane 0 (waiting for `a`) passes through the whole row.
        assert!(
            segs.iter()
                .any(|(_, p)| p == &vec![(COL_W / 2.0, 0.0), (COL_W / 2.0, 44.0)])
        );
    }

    #[test]
    fn open_spec_picks_the_side_that_has_the_file() {
        let t = DiffTarget::Commit {
            hash: "abc".into(),
            path: "a.rs".into(),
            old_path: None,
            status: CommitFileStatus::Modified,
        };
        assert_eq!(open_spec(&t), ("a.rs".into(), Some("abc".to_string())));
        let del = DiffTarget::Commit {
            hash: "abc".into(),
            path: "a.rs".into(),
            old_path: None,
            status: CommitFileStatus::Deleted,
        };
        assert_eq!(open_spec(&del).1.as_deref(), Some("abc^"));
        let wt = DiffTarget::Compare {
            base: "main".into(),
            target: None,
            mode: CompareMode::MergeBase,
            path: "a.rs".into(),
            old_path: None,
            status: CommitFileStatus::Modified,
        };
        assert_eq!(open_spec(&wt).1, None, "the working tree file itself");
    }
}
