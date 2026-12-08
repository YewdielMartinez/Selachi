//! Tab rows and the subagent rows nested under them. Moved out of `unified_sidebar.rs`.

use super::*;
use std::time::Instant;
use crate::menus::{MenuItem, child_items, to_mk_items};
use crate::sidebar_view::{ChildRow, CloseFocusedRow};
use crate::spaces::{row_subtitle, row_time};
use ui_kit::StatusGlyph;

/// A tab as a nested row: mark, title and model / branch · state, elapsed time and status glyph.
pub(super) fn tab_row(
    p: &UnifiedProps,
    info: &TabInfo,
    nested: bool,
    now: Instant,
) -> impl IntoElement + use<> {
    let t = p.theme;
    let c = t.colors;
    let ty = t.typography;
    let id = info.id;
    let selected = Some(id) == p.active;
    let l = &p.layout.sidebar;
    let subtitle = row_subtitle(info, l.row_model);
    let time = row_time(info, l.row_time, now);
    let (view_sel, view_close, view_hover, view_key, view_map) = (
        p.view.clone(),
        p.view.clone(),
        p.view.clone(),
        p.view.clone(),
        p.view.clone(),
    );
    let menu = p.menus.get(format!("tab-{}", id.as_u64()));
    let facts = p.tab_menu.get(&id).copied().unwrap_or_default();
    let flags = p.flags.get(&id).copied().unwrap_or_default();
    let has_children = p.lineage.children.contains_key(&id) || p.lineage.mapped.contains(&id);
    let show_close = close_visible(selected, p.hovered_row, id);
    // The "..." stays while its menu is open (the pointer is over the menu, not the row).
    let show_actions = show_close || menu.handle().is_open();
    let lead = crate::agents::lead_icon(&info.icon, 16.0, if selected { c.text } else { c.muted });
    let bg = pill_bg(t, p.glass, selected);
    let close_bg: Hsla = if p.glass {
        glass_selected(t)
    } else {
        c.surface_4.into()
    };
    let row = div()
        .id(("urow", id))
        .relative()
        .occlude()
        .w_full()
        .h(px(if subtitle.is_some() { 40.0 } else { 32.0 }))
        .my(px(1.0))
        .px(px(10.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .rounded(px(Radius::PILL))
        .cursor_pointer()
        .when(selected, move |d| d.bg(bg))
        .when(!selected, move |d| d.hover(move |s| s.bg(bg)))
        .on_hover(move |hovered, _, cx| {
            view_hover.update(cx, |v, cx| v.set_row_hover(id, *hovered, cx))
        })
        .on_click(move |e, _, cx| {
            send(&view_sel, cx, SidebarEvent::Select(id));
            if e.click_count() >= 2 {
                send(&view_sel, cx, SidebarEvent::KeepPreview(id));
            }
        })
        // Keyboard: a tab stop; Delete closes it (the shell asks first when it is running).
        .key_context("SidebarRow")
        .on_action(move |_: &CloseFocusedRow, _, cx| {
            send(&view_key, cx, SidebarEvent::Close(id));
        })
        .tab_stop_row(focus_bg(t, p.glass))
        .debug_selector(move || format!("urow-{}", id.as_u64()))
        .child(lead)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_md))
                        .text_color(c.text)
                        .when(flags.preview, |d| d.italic())
                        .child(info.title.clone()),
                )
                .children(subtitle.map(|s| {
                    div()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(s))
                })),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(1.0))
                // Swap, not stack: the glyph and the time keep their space (no reflow of
                // the title) but are not painted while the x takes their place.
                .when(show_close, |d| d.invisible())
                .children(flags.pinned.then(|| icon(Icon::Pin, 12.0, c.muted)))
                .children(info.status.map(|s| StatusGlyph::new(t, s)))
                .children(time.map(|tm| {
                    div()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(tm))
                })),
        )
        // A parent that delegated: the subagent map of its session (next to the close x).
        .children((show_actions && has_children).then(|| {
            div()
                .absolute()
                .right(px(58.0))
                .top_0()
                .h_full()
                .flex()
                .items_center()
                .child(
                    div().rounded(px(Radius::CHIP)).bg(close_bg).child(
                        IconButton::new(
                            SharedString::from(format!("urow-map-{}", id.as_u64())),
                            t,
                            ui_agentmap::MAP_ICON,
                        )
                        .glass(p.glass)
                        .passthrough(true)
                        .size(22.0)
                        .icon_size(12.0)
                        .tooltip("Mapa de subagentes")
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            send(&view_map, cx, SidebarEvent::OpenAgentMap(id));
                        }),
                    ),
                )
        }))
        // The same menu as the right click.
        .children(show_actions.then(|| {
            div()
                .absolute()
                .right(px(32.0))
                .top_0()
                .h_full()
                .flex()
                .items_center()
                .child(
                    div()
                        .rounded(px(Radius::CHIP))
                        .bg(close_bg)
                        .child(menu_button(
                            t,
                            p.glass,
                            format!("urow-more-{}", id.as_u64()),
                            Icon::Dots,
                            "Más opciones de la pestaña",
                            &menu,
                        )),
                )
        }))
        .children(show_close.then(|| {
            div()
                .absolute()
                .right(px(6.0))
                .top_0()
                .h_full()
                .flex()
                .items_center()
                .child(
                    div().rounded(px(Radius::CHIP)).bg(close_bg).child(
                        IconButton::new(
                            SharedString::from(format!("urow-close-{}", id.as_u64())),
                            t,
                            Icon::Close,
                        )
                        .glass(p.glass)
                        .passthrough(true)
                        .size(22.0)
                        .icon_size(10.0)
                        .tooltip("Cerrar (Ctrl+W)")
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            send(&view_close, cx, SidebarEvent::Close(id));
                        }),
                    ),
                )
        }));
    let items = to_mk_items(&facts.items(id, flags.pinned), pick(p.view));
    div().when(nested, |d| d.pl(px(12.0))).child(menu.wrap(
        format!("urow-ctx-{}", id.as_u64()),
        t,
        items,
        row,
    ))
}

/// A delegated thread nested under its parent tab: agent mark, title, state line and status glyph.
/// It is a tab stop with the standard 2 px keyboard ring (`ui_kit::focus`).
#[derive(IntoElement)]
struct ChildRowEl {
    theme: Theme,
    glass: bool,
    view: Entity<SidebarView>,
    row: ChildRow,
    selected: bool,
    /// Its menu (right click and the "..." button).
    items: Vec<MenuItem>,
    menu: RowMenu,
}

impl ChildRowEl {
    fn new(p: &UnifiedProps, row: &ChildRow, parent: TabId) -> Self {
        let finished: Vec<i64> = p
            .lineage
            .children
            .get(&parent)
            .map(|rows| {
                rows.iter()
                    .filter(|r| r.finished)
                    .map(|r| r.thread)
                    .collect()
            })
            .unwrap_or_default();
        let items = child_items(row.thread, row.running, finished);
        Self {
            theme: *p.theme,
            glass: p.glass,
            view: p.view.clone(),
            selected: row.tab.is_some() && row.tab == p.active,
            row: row.clone(),
            items,
            menu: p.menus.get(format!("child-{}", row.thread)),
        }
    }
}

/// What a line of the subagents list does when clicked.
#[derive(Clone, Copy, PartialEq, Eq)]
enum KidsAction {
    /// The chip: fold / unfold the list.
    Fold,
    /// «Ver todos» / «Ver menos».
    More,
}

/// The chip «3 subagentes · 1 en marcha» under a parent row, and the «Ver todos» line at the end of a
/// long list. A tab stop with the standard keyboard ring.
#[derive(IntoElement)]
struct KidsLine {
    theme: Theme,
    glass: bool,
    view: Entity<SidebarView>,
    parent: TabId,
    label: SharedString,
    /// The chevron of the chip (`None`: a plain line).
    open: Option<bool>,
    running: bool,
    action: KidsAction,
}

impl RenderOnce for KidsLine {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let tag = match self.action {
            KidsAction::Fold => "fold",
            KidsAction::More => "more",
        };
        let id = gpui::ElementId::from(SharedString::from(format!(
            "ukids-{tag}-{}",
            self.parent.as_u64()
        )));
        let handle = ui_kit::focus::handle(window, cx, &id);
        let bg = pill_bg(&t, self.glass, false);
        let (view, parent, action) = (self.view.clone(), self.parent, self.action);
        let el = div()
            .id(id.clone())
            .occlude()
            .w_full()
            .h(px(24.0))
            .my(px(1.0))
            .pl(px(36.0))
            .pr(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .rounded(px(Radius::PILL))
            .cursor_pointer()
            .hover(move |s| s.bg(bg))
            .on_click(move |_, _, cx| {
                view.update(cx, |v, cx| match action {
                    KidsAction::Fold => v.toggle_kids(parent, cx),
                    KidsAction::More => v.toggle_kids_all(parent, cx),
                })
            })
            .children(self.open.map(|open| {
                icon(
                    if open {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    },
                    12.0,
                    c.muted,
                )
            }))
            .child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(if self.running { c.accent } else { c.muted })
                    .child(self.label),
            );
        ui_kit::focus::wire(el, Some(handle), &id, Radius::PILL, c.accent)
    }
}

/// What is listed under a parent row that delegated: the chip, which subagents, and the extra line.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct KidsPlan {
    /// `3 subagentes · 1 en marcha`.
    pub summary: String,
    pub running: usize,
    /// Indices into the parent's rows; empty while the chip is folded.
    pub rows: Vec<usize>,
    /// `Ver todos (8)` / `Ver menos`.
    pub more: Option<String>,
}

/// Pure: the chip, the first five subagents (the running ones first) and «Ver todos». `None` when
/// the row delegated nothing.
pub(crate) fn kids_plan(rows: &[ChildRow], folded: bool, all: bool) -> Option<KidsPlan> {
    if rows.is_empty() {
        return None;
    }
    let running = rows.iter().filter(|r| r.running).count();
    let summary = ui_chat::subagents_summary(rows.len(), running);
    if folded {
        return Some(KidsPlan {
            summary,
            running,
            rows: Vec::new(),
            more: None,
        });
    }
    let depths: Vec<usize> = rows.iter().map(|r| r.depth).collect();
    let flags: Vec<bool> = rows.iter().map(|r| r.running).collect();
    let keep = ui_chat::visible_rows(&depths, &flags, all);
    let more = if keep.len() < rows.len() {
        Some(format!("Ver todos ({})", rows.len()))
    } else if all && depths.iter().filter(|d| **d == 0).count() > ui_chat::COLLAPSE_AFTER {
        Some("Ver menos".to_string())
    } else {
        None
    };
    Some(KidsPlan {
        summary,
        running,
        rows: keep,
        more,
    })
}

/// The lines under a parent row: the chip, up to five subagents (the running ones first) and
/// «Ver todos». Nothing when the row delegated nothing.
pub(super) fn kids_block(p: &UnifiedProps, parent: TabId) -> Vec<gpui::AnyElement> {
    let Some(rows) = p.lineage.children.get(&parent) else {
        return Vec::new();
    };
    let folded = p.kids_folded.contains(&parent);
    let all = p.kids_all.contains(&parent);
    let Some(plan) = kids_plan(rows, folded, all) else {
        return Vec::new();
    };
    let running = plan.running;
    let line = |label: String, open: Option<bool>, running: bool, action: KidsAction| {
        KidsLine {
            theme: *p.theme,
            glass: p.glass,
            view: p.view.clone(),
            parent,
            label: label.into(),
            open,
            running,
            action,
        }
        .into_any_element()
    };
    let mut out = vec![line(
        plan.summary.clone(),
        Some(!folded),
        running > 0,
        KidsAction::Fold,
    )];
    out.extend(
        plan.rows
            .iter()
            .map(|i| ChildRowEl::new(p, &rows[*i], parent).into_any_element()),
    );
    if let Some(more) = plan.more {
        out.push(line(more, None, false, KidsAction::More));
    }
    out
}

impl RenderOnce for ChildRowEl {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (thread, tab) = (self.row.thread, self.row.tab);
        let id = gpui::ElementId::from(SharedString::from(format!("uchild-{thread}")));
        let handle = ui_kit::focus::handle(window, cx, &id);
        let group = SharedString::from(format!("uchild-g-{thread}"));
        let menu = self.menu.clone();
        let more_visible = menu.handle().is_open();
        let bg = pill_bg(&t, self.glass, self.selected);
        let view = self.view.clone();
        let mark = ui_kit::AgentMark::from_name(&self.row.agent);
        let el = div()
            .id(id.clone())
            .group(group.clone())
            .relative()
            .occlude()
            .w_full()
            .h(px(34.0))
            .my(px(1.0))
            .pl(px(38.0 + 14.0 * self.row.depth as f32))
            .pr(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .rounded(px(Radius::PILL))
            .cursor_pointer()
            .when(self.selected, move |d| d.bg(bg))
            .when(!self.selected, move |d| d.hover(move |s| s.bg(bg)))
            .on_click(move |_, _, cx| match tab {
                Some(tab) => send(&view, cx, SidebarEvent::Select(tab)),
                None => send(&view, cx, SidebarEvent::OpenThread(thread)),
            })
            .child(ui_kit::agent_icon(
                mark,
                14.0,
                if self.selected { c.text } else { c.muted },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.text)
                            .child(self.row.title.clone()),
                    )
                    .child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(self.row.subtitle.clone()),
                    ),
            )
            .children(self.row.status.map(|s| StatusGlyph::new(&t, s)))
            // The same menu as the right click, shown while the pointer is over the row.
            .child(
                div()
                    .absolute()
                    .right(px(4.0))
                    .top_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .opacity(if more_visible { 1.0 } else { 0.0 })
                    .group_hover(group, |s| s.opacity(1.0))
                    .child(menu_button(
                        &t,
                        self.glass,
                        format!("uchild-more-{thread}"),
                        Icon::Dots,
                        "Más opciones del hilo",
                        &menu,
                    )),
            );
        let el = ui_kit::focus::wire(el, Some(handle), &id, Radius::PILL, c.accent);
        menu.wrap(
            format!("uchild-ctx-{thread}"),
            &t,
            to_mk_items(&self.items, pick(&self.view)),
            el,
        )
    }
}
