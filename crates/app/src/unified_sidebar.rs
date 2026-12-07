//! Body of the unified sidebar (preset "Espacios unificados", docs/olas/ola-5.md 5.10): quick
//! actions, a row of panel buttons, the spaces with their tabs nested as rows, and a footer with
//! the usage meter and the settings button. `collapsed` is the icon-only column (Ctrl+B, S class).
//!
//! Only real data is painted: spaces come from the open tabs and the store's favorites, rows from
//! the tabs' own `TabInfo`. Nothing here ticks: the elapsed time is recomputed on render and the
//! only animation is the shark-bars spinner of a tab that is running a command.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    App, Bounds, ClickEvent, Div, Entity, Hsla, IntoElement, Pixels, SharedString, Stateful,
    Transformation, Window, canvas, div, prelude::*, px, radians,
};
use panel_api::{TabId, TabInfo};
use store::ResolvedLayout;
use theme::{Radius, Theme};
use ui_kit::{
    Button, DitherMeter, EmptyState, Icon, IconButton, RowMenu, RowMenus, SectionLabel,
    StatusGlyph, glass_hover, glass_selected, icon,
};
use ui_launcher::{Launcher, LauncherAction, RunState, Suggestion};

use crate::menus::{MenuItem, MenuPick, TabMenuFacts, child_items, space_items, to_mk_items};
use crate::paths::same_path;
use crate::projects::Dest;
use crate::rail::RailItem;
use crate::sidebar_view::{
    ChildRow, CloseFocusedRow, Lineage, OpenSpaceMenu, RowFocus, SidebarEvent, SidebarView,
    focus_bg, send,
};
use crate::spaces::{Space, row_subtitle, row_time};
use crate::tab_state::TabFlags;

/// What the unified sidebar needs to paint, prepared by the shell.
pub struct UnifiedProps<'a> {
    pub theme: &'a Theme,
    pub layout: &'a ResolvedLayout,
    pub tabs: &'a [TabInfo],
    /// Pinned / preview flags of the tabs that have any.
    pub flags: &'a HashMap<TabId, TabFlags>,
    pub active: Option<TabId>,
    pub view: &'a Entity<SidebarView>,
    /// The column is glass: pills are translucent.
    pub glass: bool,
    pub spaces: Vec<Space>,
    /// Keys of the spaces that are folded.
    pub folded: &'a HashSet<PathBuf>,
    /// Delegations nested under their parent tab.
    pub lineage: &'a Lineage,
    /// Parent rows whose subagents are folded behind the chip / that list every one of them.
    pub kids_folded: &'a HashSet<TabId>,
    pub kids_all: &'a HashSet<TabId>,
    /// The «Lanzador» list of each project that has launchers or suggestions (by project root).
    pub launchers: &'a HashMap<PathBuf, LauncherSection>,
    /// Projects whose «Lanzador» list is folded.
    pub launchers_folded: &'a HashSet<PathBuf>,
    /// The tab row under the pointer (state kept by the shell).
    pub hovered_row: Option<TabId>,
    /// The space header under the pointer (by its key, not its position).
    pub hovered_space: Option<PathBuf>,
    /// The project new terminals and chats go to (its header is tinted).
    pub selected: Option<&'a PathBuf>,
    /// What "Nueva pestaña" says about where a new tab goes.
    pub dest: &'a Dest,
    /// No project was added by hand: the list shows its empty state.
    pub known_empty: bool,
    /// Where each project header was painted (for the keyboard menu).
    pub header_bounds: &'a Rc<RefCell<HashMap<PathBuf, Bounds<Pixels>>>>,
    pub usage: Usage,
    /// The context menu of every row (right click and its "..." button share it).
    pub menus: &'a RowMenus,
    /// What each tab's menu depends on (computed by the shell).
    pub tab_menu: &'a HashMap<TabId, TabMenuFacts>,
}

/// What the «Lanzador» list of one project shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LauncherSection {
    /// The project's saved launchers, in the order they were saved.
    pub rows: Vec<(Launcher, RunState)>,
    /// Suggestions of its folder that are not saved yet.
    pub suggestions: usize,
}

/// Pure: the saved launchers of `root` with their state, and how many suggestions are left.
/// `None` when the list is switched off (`[sidebar] show_launchers = false`) or it has neither
/// launchers nor suggestions (nothing is painted then).
pub fn launcher_section(
    show: bool,
    items: &[Launcher],
    state: impl Fn(u64) -> RunState,
    root: &Path,
    found: &[Suggestion],
) -> Option<LauncherSection> {
    if !show {
        return None;
    }
    let rows: Vec<(Launcher, RunState)> = items
        .iter()
        .filter(|l| l.belongs_to(root))
        .map(|l| (l.clone(), state(l.id)))
        .collect();
    let suggestions = ui_launcher::unsaved(found, items).len();
    (!rows.is_empty() || suggestions > 0).then_some(LauncherSection { rows, suggestions })
}

/// Normalized key of a folder for grouping the sidebar's spaces: `/` and `\` are the same
/// separator, the `\\?\` verbatim prefix is dropped, trailing separators are ignored and (on
/// Windows) letters compare case-insensitively. Two spellings of one folder (`C:/repo`,
/// `C:\repo\`, `\\?\C:\REPO`) share a key; folders that only look alike (`C:\a` vs `C:\ab`) do not.
pub fn space_key(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    let s = match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => s.strip_prefix(r"\\?\").unwrap_or(&s).to_string(),
    };
    let joined = s.trim_end_matches(['\\', '/']).replace('/', "\\");
    PathBuf::from(if cfg!(windows) {
        joined.to_lowercase()
    } else {
        joined
    })
}

/// The deepest of `candidates` that is `path` or contains it (by path components).
fn deepest_containing<'a>(path: &Path, candidates: &'a [PathBuf]) -> Option<&'a PathBuf> {
    candidates
        .iter()
        .filter(|c| crate::paths::is_within(path, c.as_path()))
        .max_by_key(|c| c.components().count())
}

/// The project folder a tab is listed under. A chat keeps its own project root (it may run in a
/// worktree elsewhere); a terminal is matched to the deepest known project that contains its
/// working directory, so one opened in a project (or a subfolder of it) stays with that project's
/// chat instead of under its git repository on its own. Falls back to the normalized project root.
/// Pure: no disk access (`is_within` compares components).
pub fn project_root_for(
    chat: bool,
    cwd: Option<&Path>,
    project_root: Option<&Path>,
    candidates: &[PathBuf],
) -> Option<PathBuf> {
    if !chat && let Some(project) = cwd.and_then(|c| deepest_containing(c, candidates)) {
        return Some(space_key(project));
    }
    project_root.map(space_key)
}

/// The project a click on a tab selects (where the next terminal/chat opens). Prefers the deepest
/// project among `known` and the tab's own root that contains the tab's folder, so selecting a
/// terminal does not move the destination to its git repository or to a parent project. Returns
/// that folder as it is written (the store's spelling is preserved).
pub fn selection_root(
    cwd: Option<&Path>,
    project_root: Option<&Path>,
    known: &[PathBuf],
) -> Option<PathBuf> {
    let mut candidates = known.to_vec();
    if let Some(root) = project_root {
        candidates.push(root.to_path_buf());
    }
    if let Some(project) = cwd.and_then(|c| deepest_containing(c, &candidates)) {
        return Some(project.clone());
    }
    project_root.or(cwd).map(Path::to_path_buf)
}

/// `infos` with every tab's `project_root` rewritten to the space it belongs to (see
/// [`project_root_for`]). `None` when nothing changes, so the caller keeps borrowing the original
/// list. The rows still paint the tab's own title and state; only the grouping key changes.
pub fn regroup_infos(infos: &[TabInfo], candidates: &[PathBuf]) -> Option<Vec<TabInfo>> {
    let mut out: Vec<TabInfo> = infos.to_vec();
    let mut changed = false;
    for info in &mut out {
        let chat = matches!(&info.icon, panel_api::TabIcon::Brand(_));
        let next = project_root_for(
            chat,
            info.cwd.as_deref(),
            info.project_root.as_deref(),
            candidates,
        );
        if next != info.project_root {
            info.project_root = next;
            changed = true;
        }
    }
    changed.then_some(out)
}

/// The compact usage meter of the footer.
#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    /// `0.0..=1.0`; `None` = unknown (an empty meter, nothing invented).
    pub fraction: Option<f32>,
    /// `65 %`, or `estimado` when there is no official figure.
    pub label: SharedString,
}

fn pill_bg(theme: &Theme, glass: bool, selected: bool) -> Hsla {
    match (glass, selected) {
        (true, true) => glass_selected(theme),
        (true, false) => glass_hover(theme),
        (false, true) => theme.colors.surface_3.into(),
        (false, false) => theme.colors.surface_2.into(),
    }
}

/// The x of a tab row paints on the selected row and on the hovered one, nowhere else.
/// The x shows only on the row under the pointer, selected or not: at rest every row keeps
/// its status glyph and time visible (Ctrl+W still closes the selected tab).
pub fn close_visible(_selected: bool, hovered: Option<TabId>, id: TabId) -> bool {
    hovered == Some(id)
}

/// The new hovered key after `key` reported `hovered`: entering takes the slot, leaving clears it
/// only when the slot still holds `key` (a late "left" of the previous row must not wipe the next).
pub fn hover_transition<K: PartialEq + Copy>(
    current: Option<K>,
    key: K,
    hovered: bool,
) -> Option<K> {
    if hovered {
        Some(key)
    } else if current == Some(key) {
        None
    } else {
        current
    }
}

type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// What a menu entry reports: the shell runs the action.
fn pick(view: &Entity<SidebarView>) -> MenuPick {
    let view = view.clone();
    Rc::new(move |action, _, cx| send(&view, cx, SidebarEvent::Menu(action)))
}

/// A small button that opens (and closes) `menu` under itself: the same menu as the right click.
fn menu_button(
    theme: &Theme,
    glass: bool,
    id: String,
    ic: Icon,
    tip: &'static str,
    menu: &RowMenu,
) -> impl IntoElement + use<> {
    let handle = menu.handle().clone();
    let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
    let track = bounds.clone();
    div()
        .relative()
        .flex_none()
        .child(
            IconButton::new(SharedString::from(id), theme, ic)
                .glass(glass)
                .passthrough(true)
                .size(22.0)
                .icon_size(12.0)
                .tooltip(tip)
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    if let Some(b) = bounds.get() {
                        handle.toggle_below(b, window);
                    }
                }),
        )
        .child(
            canvas(move |b, _, _| track.set(Some(b)), |_, (), _, _| {})
                .absolute()
                .size_full(),
        )
}

/// "Nueva pestaña  Ctrl+N" / "Buscar  Ctrl+K". `detail` is a muted second line ("en TRON Project").
fn action_row(
    p: &UnifiedProps,
    id: &'static str,
    ic: Icon,
    label: &'static str,
    detail: Option<String>,
    chord: &'static str,
    on_click: Click,
) -> Stateful<Div> {
    let t = p.theme;
    let c = t.colors;
    let ty = t.typography;
    let hover = pill_bg(t, p.glass, false);
    div()
        .id(id)
        .occlude()
        .w_full()
        .h(px(if detail.is_some() { 44.0 } else { 32.0 }))
        .px(px(10.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .rounded(px(Radius::PILL))
        .cursor_pointer()
        .text_size(px(ty.ui_size_md))
        .text_color(c.text)
        .hover(move |s| s.bg(hover))
        .on_click(move |e, w, cx| on_click(e, w, cx))
        .tab_stop_row(focus_bg(t, p.glass))
        .child(icon(ic, 16.0, c.muted))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(label)
                .children(detail.map(|d| {
                    div()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(d))
                })),
        )
        .child(
            div()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.outline)
                .child(chord),
        )
}

/// The row of small panel buttons.
fn panel_icons(p: &UnifiedProps, items: Vec<RailItem>) -> Div {
    let mut row = div().flex().flex_row().flex_wrap().gap(px(1.0));
    for item in items {
        let RailItem {
            id,
            icon: ic,
            title,
            active,
            action,
        } = item;
        let mut b = IconButton::new(SharedString::from(format!("sb-{id}")), p.theme, ic)
            .size(28.0)
            .glass(p.glass)
            .active(active)
            .tooltip(title);
        if let Some(a) = action {
            let v = p.view.clone();
            // Report the button's bounds so the «Paneles» picker opens anchored under it.
            let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
            let read = bounds.clone();
            b = b.on_click(move |_, _, cx| {
                let ev = match read.get() {
                    Some(anchor) => SidebarEvent::RailAt(a.clone(), anchor, ui_kit::Side::Bottom),
                    None => SidebarEvent::Rail(a.clone()),
                };
                send(&v, cx, ev);
            });
            let track = bounds;
            row = row.child(
                div().relative().flex_none().child(b).child(
                    canvas(move |b, _, _| track.set(Some(b)), |_, (), _, _| {})
                        .absolute()
                        .size_full(),
                ),
            );
        } else {
            row = row.child(b);
        }
    }
    row
}

/// A tab as a nested row: mark, title and model / branch · state, elapsed time and status glyph.
fn tab_row(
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
fn kids_block(p: &UnifiedProps, parent: TabId) -> Vec<gpui::AnyElement> {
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

/// A space header. A project: its folder name, branch and dirty dot; a click selects it (it is
/// where new terminals and chats go: tinted with the accent, which the active tab's grey pill
/// never is), the chevron folds it, and on hover a "+" (new terminal / chat here) and a "..." (the
/// menu, also on right click and Shift+F10) appear over its right edge. A status / agent group
/// (no folder) just folds.
fn space_header(p: &UnifiedProps, s: &Space, folded: bool) -> impl IntoElement + use<> {
    let t = p.theme;
    let c = t.colors;
    let ty = t.typography;
    let key = s.key();
    let root = s.root.clone();
    let open = s.is_open();
    let project = !root.as_os_str().is_empty();
    let selected = project && p.selected.is_some_and(|sel| same_path(sel, &root));
    let missing = s.missing;
    let hover = pill_bg(t, p.glass, false);
    let tint: Hsla = Hsla {
        a: 0.17,
        ..Hsla::from(c.accent)
    };
    let show_buttons = project && p.hovered_space.as_ref() == Some(&key);
    let (view, view_chev, view_plus, view_hover) = (
        p.view.clone(),
        p.view.clone(),
        p.view.clone(),
        p.view.clone(),
    );
    let menu = p.menus.get(format!("space-{}", key.to_string_lossy()));
    let key_handle = menu.handle().clone();
    let chevron = {
        let tone = if selected { c.accent } else { c.muted };
        let g = icon(Icon::ChevronRight, 12.0, tone);
        if open && !folded {
            g.with_transformation(Transformation::rotate(radians(std::f32::consts::FRAC_PI_2)))
        } else {
            g
        }
    };
    let dirty_dot = s.dirty.then(|| {
        div()
            .size(px(6.0))
            .flex_none()
            .rounded_full()
            .bg(gpui::rgb(t.terminal.ansi[3]))
    });
    // Ids and hover are keyed by the space (its project path), never by its position: spaces
    // fold, reorder and appear while the pointer is over the list.
    let key_str = key.to_string_lossy().into_owned();
    let hover_key = key.clone();
    let focus = focus_bg(t, p.glass);
    let name_color = if missing {
        c.outline
    } else if selected {
        c.accent
    } else if open || project {
        c.text
    } else {
        c.muted
    };
    let bounds = p.header_bounds.clone();
    let bounds_key = root.clone();
    let (root_click, root_menu) = (root.clone(), root.clone());
    let root_plus = root.clone();
    let click_key = key.clone();
    let chev_key = key;
    let header = div()
        .id(SharedString::from(format!("space:{key_str}")))
        .relative()
        .occlude()
        .w_full()
        .h(px(30.0))
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .rounded(px(Radius::CONTROL))
        .cursor_pointer()
        .when(selected, move |d| d.bg(tint))
        .when(!selected, move |d| d.hover(move |st| st.bg(hover)))
        .on_hover(move |hovered, _, cx| {
            view_hover.update(cx, |v, cx| v.set_space_hover(&hover_key, *hovered, cx))
        })
        .on_click(move |_, _, cx| {
            send(
                &view,
                cx,
                if project {
                    SidebarEvent::SelectSpace(root_click.clone())
                } else {
                    SidebarEvent::ToggleSpace(click_key.clone())
                },
            );
        })
        .tab_stop_row(focus)
        .key_context("SidebarSpace")
        .on_action(move |_: &OpenSpaceMenu, window, _| {
            if !project {
                return;
            }
            let b = bounds.borrow().get(&bounds_key).copied();
            if let Some(b) = b {
                key_handle.open_below(b, window);
            }
        })
        .debug_selector({
            let k = key_str.clone();
            move || format!("space-{k}")
        })
        // Where the header was painted: the keyboard menu opens right under it.
        .child({
            let bounds = p.header_bounds.clone();
            let k = root;
            canvas(
                move |b, _, _| {
                    if project {
                        bounds.borrow_mut().insert(k.clone(), b);
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
        })
        .child(if open {
            // The chevron folds; the rest of the header selects.
            div()
                .id(SharedString::from(format!("space-fold:{key_str}")))
                .debug_selector({
                    let k = key_str.clone();
                    move || format!("space-fold-{k}")
                })
                .occlude()
                .size(px(18.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(Radius::CHIP))
                .when(project, |d| d.hover(move |st| st.bg(hover)))
                .tooltip(ui_kit::Tooltip::text(
                    t,
                    if folded { "Desplegar" } else { "Plegar" },
                ))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    send(&view_chev, cx, SidebarEvent::ToggleSpace(chev_key.clone()));
                })
                .child(chevron)
                .into_any_element()
        } else {
            div().size(px(18.0)).flex_none().into_any_element()
        })
        .child(
            div()
                .min_w_0()
                .flex_1()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_md))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(name_color)
                .child(SharedString::from(s.name.clone())),
        )
        // How many tabs the project has (visible even while it is folded).
        .children((open && !show_buttons).then(|| {
            div()
                .flex_none()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.outline)
                .child(SharedString::from(s.tabs.len().to_string()))
        }))
        .children(missing.then(|| {
            div()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.outline)
                .whitespace_nowrap()
                .child("no encontrada")
        }))
        .children(s.branch.clone().filter(|_| !missing).map(|b| {
            div()
                .max_w(px(90.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(SharedString::from(b))
        }))
        .children(dirty_dot)
        .children(show_buttons.then(|| {
            let bg: Hsla = if p.glass {
                glass_selected(t)
            } else {
                c.surface_3.into()
            };
            div()
                .absolute()
                .right(px(4.0))
                .top_0()
                .h_full()
                .flex()
                .items_center()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(1.0))
                        .rounded(px(Radius::CHIP))
                        .bg(bg)
                        .when(!missing, |d| {
                            d.child(
                                IconButton::new(
                                    SharedString::from(format!("space-add:{key_str}")),
                                    t,
                                    Icon::Plus,
                                )
                                .glass(p.glass)
                                .passthrough(true)
                                .size(22.0)
                                .icon_size(12.0)
                                .tooltip("Nueva terminal o chat aquí")
                                .on_click(move |e, _, cx| {
                                    cx.stop_propagation();
                                    send(
                                        &view_plus,
                                        cx,
                                        SidebarEvent::SpaceMenu {
                                            root: root_plus.clone(),
                                            at: e.position(),
                                            full: false,
                                        },
                                    );
                                }),
                            )
                        })
                        .child(menu_button(
                            t,
                            p.glass,
                            format!("space-more:{key_str}"),
                            Icon::Dots,
                            "Más opciones del proyecto",
                            &menu,
                        )),
                )
        }));
    let items = if project {
        to_mk_items(
            &space_items(&root_menu, true, missing, !s.tabs.is_empty()),
            pick(p.view),
        )
    } else {
        Vec::new()
    };
    menu.wrap(format!("space-ctx:{key_str}"), t, items, header)
}

/// The "+" of the "Espacios" header: add a project (the menu opens under it).
fn add_project_button(p: &UnifiedProps) -> impl IntoElement + use<> {
    let view = p.view.clone();
    IconButton::new("sb-add-project", p.theme, Icon::FolderPlus)
        .glass(p.glass)
        .size(22.0)
        .icon_size(12.0)
        .tooltip("Agregar proyecto")
        .on_click(move |e, _, cx| send(&view, cx, SidebarEvent::AddProjectMenu(e.position())))
}

/// No project was ever added or opened: a short explanation and the one thing to do about it.
fn empty_projects(p: &UnifiedProps) -> impl IntoElement + use<> {
    let view = p.view.clone();
    div().id("sb-empty-projects").px(px(4.0)).child(
        EmptyState::new(p.theme, "Sin proyectos agregados")
            .icon(Icon::Folder)
            .icon_size(24.0)
            .body("Agrega una carpeta: las nuevas terminales y chats se abrirán dentro de ella.")
            .padding_y(12.0)
            .action(
                Button::tonal("sb-empty-add", p.theme, "Agregar proyecto")
                    .icon(Icon::Plus)
                    .on_click(move |e, _, cx| {
                        send(&view, cx, SidebarEvent::AddProjectMenu(e.position()))
                    }),
            ),
    )
}

fn footer(p: &UnifiedProps) -> impl IntoElement + use<> {
    let t = p.theme;
    let c = t.colors;
    let ty = t.typography;
    let view = p.view.clone();
    let usage_view = p.view.clone();
    div()
        .flex_none()
        .h(px(44.0))
        .px(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .id("sb-usage")
                .occlude()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .cursor_pointer()
                .tab_stop_row(focus_bg(t, p.glass))
                .on_click(move |_, _, cx| {
                    send(&usage_view, cx, SidebarEvent::ToggleUsage);
                })
                .child(DitherMeter::new(t).segments(6).value(p.usage.fraction))
                .child(
                    div()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .whitespace_nowrap()
                        .child(SharedString::from(format!("Uso  {}", p.usage.label))),
                ),
        )
        .child(
            IconButton::new("sb-settings", t, Icon::Settings)
                .glass(p.glass)
                .size(30.0)
                .tooltip("Ajustes (Ctrl+,)")
                .on_click(move |_, _, cx| send(&view, cx, SidebarEvent::Settings)),
        )
}

/// The chevron at the top of the sidebar that folds it to icons (points left).
pub fn collapse_button(
    theme: &Theme,
    glass: bool,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let c = theme.colors;
    let hover = pill_bg(theme, glass, false);
    div()
        .id("sb-collapse")
        .occlude()
        .size(px(28.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(Radius::PILL))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .tooltip(ui_kit::Tooltip::text(
            theme,
            "Plegar la barra lateral (Ctrl+B)",
        ))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(
            icon(Icon::ChevronRight, 16.0, c.muted)
                .with_transformation(Transformation::rotate(radians(std::f32::consts::PI))),
        )
}

/// A «Lanzador» row of a project: running dot, name and play / stop + restart.
fn launcher_row(
    p: &UnifiedProps,
    launcher: &Launcher,
    state: RunState,
    hover: Hsla,
) -> impl IntoElement + use<> {
    let t = p.theme;
    let c = t.colors;
    let ty = t.typography;
    let id = launcher.id;
    let dot = match state {
        RunState::Running => Some(c.accent),
        RunState::Idle => Some(c.outline),
        RunState::Stopped => None,
    };
    let glass = p.glass;
    let button = move |name: &str, ic: Icon, tip: &'static str| {
        IconButton::new(SharedString::from(format!("ulnc-{name}-{id}")), t, ic)
            .glass(glass)
            .size(20.0)
            .icon_size(11.0)
            .tooltip(tip)
    };
    let mut row = div()
        .id(SharedString::from(format!("ulnc-{id}")))
        .w_full()
        .h(px(24.0))
        .my(px(1.0))
        .pl(px(36.0))
        .pr(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(Radius::PILL))
        .hover(move |s| s.bg(hover))
        .child(
            div()
                .size(px(6.0))
                .flex_none()
                .rounded_full()
                .children(dot.map(|d| div().size_full().rounded_full().bg(d))),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_sm))
                .text_color(if state == RunState::Stopped {
                    c.muted
                } else {
                    c.text
                })
                .child(SharedString::from(launcher.name.clone())),
        );
    if state == RunState::Running {
        let restart = launcher.clone();
        row = row
            .child(
                button("restart", Icon::Update, "Reiniciar").on_click(move |_, _, cx| {
                    crate::launcher_host::run_action(LauncherAction::Restart(restart.clone()), cx)
                }),
            )
            .child(
                button("stop", Icon::Stop, "Detener (Ctrl+C)").on_click(move |_, _, cx| {
                    crate::launcher_host::run_action(LauncherAction::Stop(id), cx)
                }),
            );
    } else {
        let run = launcher.clone();
        let tip = if state == RunState::Idle {
            "Ejecutar de nuevo"
        } else {
            "Ejecutar en una pestaña nueva"
        };
        row = row.child(button("play", Icon::Play, tip).on_click(move |_, _, cx| {
            crate::launcher_host::run_action(LauncherAction::Run(run.clone()), cx)
        }));
    }
    row
}

/// The «Lanzador» list under a project: a foldable chip with the "+", its saved launchers and a
/// line for the suggestions that are not saved yet.
fn launcher_block(p: &UnifiedProps, root: &Path, sec: &LauncherSection) -> gpui::AnyElement {
    let t = p.theme;
    let c = t.colors;
    let ty = t.typography;
    let folded = p.launchers_folded.contains(root);
    let hover = pill_bg(t, p.glass, false);
    let key = root.to_string_lossy().into_owned();
    let running = sec
        .rows
        .iter()
        .filter(|(_, s)| *s == RunState::Running)
        .count();
    let label = if running > 0 {
        format!("Lanzador · {running} en marcha")
    } else {
        "Lanzador".to_string()
    };
    let (view, root_fold, root_plus) = (p.view.clone(), root.to_path_buf(), root.to_path_buf());
    let chip = div()
        .id(SharedString::from(format!("ulnc-chip:{key}")))
        .occlude()
        .w_full()
        .h(px(24.0))
        .my(px(1.0))
        .pl(px(36.0))
        .pr(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(Radius::PILL))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_click(move |_, _, cx| {
            view.update(cx, |v, cx| v.toggle_launchers(&root_fold, cx));
        })
        .tab_stop_row(focus_bg(t, p.glass))
        .child(icon(
            if folded {
                Icon::ChevronRight
            } else {
                Icon::ChevronDown
            },
            12.0,
            c.muted,
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_xs))
                .text_color(if running > 0 { c.accent } else { c.muted })
                .child(SharedString::from(label)),
        )
        .child(
            IconButton::new(SharedString::from(format!("ulnc-add:{key}")), t, Icon::Plus)
                .glass(p.glass)
                .size(20.0)
                .icon_size(11.0)
                .tooltip("Nuevo lanzador en este proyecto")
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    crate::launcher_host::open_panel(root_plus.clone(), true, cx);
                }),
        );
    let mut block = div().flex().flex_col().child(chip);
    if !folded {
        for (l, state) in &sec.rows {
            block = block.child(launcher_row(p, l, *state, hover));
        }
        if sec.suggestions > 0 {
            let root_open = root.to_path_buf();
            block = block.child(
                div()
                    .id(SharedString::from(format!("ulnc-sug:{key}")))
                    .w_full()
                    .h(px(22.0))
                    .pl(px(52.0))
                    .pr(px(6.0))
                    .flex()
                    .items_center()
                    .rounded(px(Radius::PILL))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.outline)
                    .on_click(move |_, _, cx| {
                        crate::launcher_host::open_panel(root_open.clone(), false, cx)
                    })
                    .child(SharedString::from(if sec.suggestions == 1 {
                        "1 sugerencia".to_string()
                    } else {
                        format!("{} sugerencias", sec.suggestions)
                    })),
            );
        }
    }
    block.into_any_element()
}

/// The full sidebar body: scrolling middle plus the pinned footer.
pub fn unified_content(p: &UnifiedProps, panel_items: Vec<RailItem>) -> Stateful<Div> {
    let t = p.theme;
    let l = &p.layout.sidebar;
    let now = Instant::now();
    let mut body = div()
        .id("usb-body")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(8.0));
    if l.show_actions {
        let (a, b) = (p.view.clone(), p.view.clone());
        body = body.child(
            div()
                .flex()
                .flex_col()
                .child(action_row(
                    p,
                    "sb-act-new",
                    Icon::Plus,
                    "Nueva pestaña",
                    Some(p.dest.line()),
                    "Ctrl+N",
                    Box::new(move |_, _, cx| send(&a, cx, SidebarEvent::NewMenu)),
                ))
                .child(action_row(
                    p,
                    "sb-act-search",
                    Icon::Search,
                    "Buscar",
                    None,
                    "Ctrl+K",
                    Box::new(move |_, _, cx| send(&b, cx, SidebarEvent::Palette)),
                )),
        );
    }
    if l.panel_icons && !panel_items.is_empty() {
        body = body.child(panel_icons(p, panel_items));
    }
    let mut spaces = div().flex().flex_col().gap(px(4.0));
    spaces = spaces.child(
        div()
            .pl(px(10.0))
            .pr(px(2.0))
            .pt(px(2.0))
            .pb(px(2.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(SectionLabel::new(t, "Espacios").uppercase(true))
            .child(add_project_button(p)),
    );
    for s in &p.spaces {
        let folded = p.folded.contains(&s.key());
        let mut block = div().flex().flex_col();
        // Rows glide when a tab opens, closes or moves (reflow); nothing runs at rest.
        let rows_of = |nested: bool| {
            let rows: Vec<(SharedString, gpui::AnyElement)> = s
                .tabs
                .iter()
                .filter(|ti| !p.lineage.nested.contains(&p.tabs[**ti].id))
                .map(|&ti| {
                    let id = p.tabs[ti].id;
                    let row = div()
                        .flex()
                        .flex_col()
                        .child(tab_row(p, &p.tabs[ti], nested, now))
                        .children(kids_block(p, id))
                        .into_any_element();
                    (SharedString::from(format!("t{}", id.as_u64())), row)
                })
                .collect();
            ui_kit::motion::ReflowList::new(SharedString::from(format!(
                "sb-rows-{}",
                s.key().to_string_lossy()
            )))
            .items(rows)
        };
        if s.headless {
            spaces = spaces.child(block.child(rows_of(false)));
            continue;
        }
        block = block.child(space_header(p, s, folded));
        if s.is_open() && !folded {
            block = block.child(rows_of(true));
        }
        if l.show_launchers
            && !(s.is_open() && folded)
            && !s.missing
            && let Some(sec) = p.launchers.get(&s.root)
        {
            block = block.child(launcher_block(p, &s.root, sec));
        }
        spaces = spaces.child(block);
    }
    if p.known_empty {
        spaces = spaces.child(empty_projects(p));
    }
    // A folder dropped anywhere on the list is added as a project.
    let view_drop = p.view.clone();
    spaces = spaces.relative().child(
        ui_kit::DropZone::new("spaces-drop", t, "Soltar para agregar como proyecto")
            .radius(10.0)
            .on_drop(move |paths, _, cx| {
                let paths = paths.to_vec();
                send(&view_drop, cx, SidebarEvent::DropOnSpace(paths));
            }),
    );
    body = body.child(spaces);
    let mut col = div().id("usb").size_full().flex().flex_col().child(body);
    if l.footer_usage {
        col = col.child(footer(p));
    }
    col
}

/// The icon-only column: expand, new tab, search, panel buttons, one icon per tab and settings.
pub fn unified_collapsed(p: &UnifiedProps, panel_items: Vec<RailItem>) -> Stateful<Div> {
    let t = p.theme;
    let l = &p.layout.sidebar;
    let view = p.view.clone();
    let mut col = div()
        .id("usb-collapsed")
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.0))
        .py(px(8.0));
    let mut top = div()
        .id("usb-collapsed-scroll")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.0));
    {
        let s = view.clone();
        top = top.child(
            IconButton::new("sb-expand", t, Icon::ChevronRight)
                .glass(p.glass)
                .tooltip("Expandir la barra lateral (Ctrl+B)")
                .on_click(move |_, _, cx| send(&s, cx, SidebarEvent::ToggleCollapsed)),
        );
    }
    if l.show_actions {
        let (a, b) = (view.clone(), view.clone());
        top = top
            .child(
                IconButton::new("sb-c-new", t, Icon::Plus)
                    .glass(p.glass)
                    .tooltip("Nueva pestaña (Ctrl+N)")
                    .on_click(move |_, _, cx| send(&a, cx, SidebarEvent::NewMenu)),
            )
            .child(
                IconButton::new("sb-c-search", t, Icon::Search)
                    .glass(p.glass)
                    .tooltip("Buscar (Ctrl+K)")
                    .on_click(move |_, _, cx| send(&b, cx, SidebarEvent::Palette)),
            );
        let c_view = view.clone();
        top = top.child(
            IconButton::new("sb-c-add-project", t, Icon::FolderPlus)
                .glass(p.glass)
                .tooltip("Agregar proyecto")
                .on_click(move |e, _, cx| {
                    send(&c_view, cx, SidebarEvent::AddProjectMenu(e.position()))
                }),
        );
    }
    if l.panel_icons {
        for item in panel_items {
            let RailItem {
                id,
                icon: ic,
                title,
                active,
                action,
            } = item;
            let mut b = IconButton::new(SharedString::from(format!("sbc-{id}")), t, ic)
                .glass(p.glass)
                .active(active)
                .tooltip(title);
            if let Some(a) = action {
                let v = view.clone();
                // The collapsed column is vertical: the picker grows to the right of the button.
                let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
                let read = bounds.clone();
                b = b.on_click(move |_, _, cx| {
                    let ev = match read.get() {
                        Some(anchor) => {
                            SidebarEvent::RailAt(a.clone(), anchor, ui_kit::Side::Right)
                        }
                        None => SidebarEvent::Rail(a.clone()),
                    };
                    send(&v, cx, ev);
                });
                let track = bounds;
                top = top.child(
                    div().relative().flex_none().child(b).child(
                        canvas(move |b, _, _| track.set(Some(b)), |_, (), _, _| {})
                            .absolute()
                            .size_full(),
                    ),
                );
            } else {
                top = top.child(b);
            }
        }
    }
    top = top.child(div().h(px(6.0)));
    for info in p.tabs {
        let id = info.id;
        let s = view.clone();
        let mut b = IconButton::new(
            SharedString::from(format!("sb-tab-{}", id.as_u64())),
            t,
            info.icon.icon(),
        )
        .glass(p.glass)
        .active(Some(id) == p.active)
        .tooltip(info.title.clone());
        b = b.on_click(move |_, _, cx| send(&s, cx, SidebarEvent::Select(id)));
        top = top.child(b);
    }
    col = col.child(top);
    if l.footer_usage {
        col = col.child(
            IconButton::new("sb-c-settings", t, Icon::Settings)
                .glass(p.glass)
                .tooltip("Ajustes (Ctrl+,)")
                .on_click(move |_, _, cx| send(&view, cx, SidebarEvent::Settings)),
        );
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u64) -> TabId {
        gpui::EntityId::from(n)
    }

    #[test]
    fn a_project_lists_its_launchers_and_the_suggestions_left() {
        let root = Path::new("C:/repo");
        let job = |id: u64, project: Option<&str>| Launcher {
            id,
            name: format!("l{id}"),
            command: format!("npm run s{id}"),
            project: project.map(PathBuf::from),
            ..Default::default()
        };
        let items = [
            job(1, Some("c:\\REPO")),
            job(2, Some("D:/other")),
            job(3, None),
        ];
        let state = |id| {
            if id == 1 {
                RunState::Running
            } else {
                RunState::Stopped
            }
        };
        let sec = launcher_section(true, &items, state, root, &[]).unwrap();
        assert_eq!(
            sec.rows.len(),
            1,
            "other projects and globals are not listed here"
        );
        assert_eq!(sec.rows[0].1, RunState::Running);
        assert_eq!(sec.suggestions, 0);

        // The switch is off (`[sidebar] show_launchers = false`): nothing is listed.
        assert_eq!(launcher_section(false, &items, state, root, &[]), None);

        // Nothing saved and nothing suggested: no list at all.
        assert_eq!(
            launcher_section(true, &items, state, Path::new("E:/none"), &[]),
            None
        );

        // A suggestion that is already saved does not count; a new one does.
        let saved = Suggestion {
            name: "x".into(),
            command: "npm run s1".into(),
            cwd: root.to_path_buf(),
        };
        let fresh = Suggestion {
            command: "npm run dev".into(),
            ..saved.clone()
        };
        let sec = launcher_section(true, &items, state, root, &[saved, fresh]).unwrap();
        assert_eq!(sec.suggestions, 1);
        let only = launcher_section(true, &[], state, root, &[fresh_for(root)]).unwrap();
        assert!(only.rows.is_empty() && only.suggestions == 1);
    }

    fn fresh_for(root: &Path) -> Suggestion {
        Suggestion {
            name: "dev".into(),
            command: "npm run dev".into(),
            cwd: root.to_path_buf(),
        }
    }

    #[test]
    fn close_shows_on_selected_and_hovered_rows_only() {
        assert!(
            !close_visible(true, None, id(1)),
            "selected row keeps its status at rest"
        );
        assert!(
            !close_visible(true, Some(id(2)), id(1)),
            "another hovered row doesn't affect it"
        );
        assert!(
            close_visible(true, Some(id(1)), id(1)),
            "hovered selected row shows the x"
        );
        assert!(
            close_visible(false, Some(id(1)), id(1)),
            "hovered row shows the x"
        );
        assert!(!close_visible(false, None, id(1)));
        assert!(!close_visible(false, Some(id(2)), id(1)));
    }

    fn kid(thread: i64, depth: usize, running: bool, finished: bool) -> ChildRow {
        ChildRow {
            thread,
            tab: None,
            title: format!("hijo {thread}").into(),
            agent: "codex".into(),
            status: None,
            subtitle: "".into(),
            depth,
            running,
            finished,
        }
    }

    #[test]
    fn subagents_nest_under_their_parent_behind_a_counting_chip() {
        assert_eq!(kids_plan(&[], false, false), None);
        let rows = vec![
            kid(1, 0, false, true),
            kid(2, 0, true, false),
            kid(3, 1, false, true),
        ];
        let plan = kids_plan(&rows, false, false).unwrap();
        assert_eq!(plan.summary, "3 subagentes · 1 en marcha");
        assert_eq!(plan.rows, vec![0, 1, 2]);
        assert_eq!(plan.more, None);
        // the chip folds the list but keeps counting
        let folded = kids_plan(&rows, true, false).unwrap();
        assert!(folded.rows.is_empty() && folded.running == 1);
    }

    #[test]
    fn long_lists_fold_after_five_and_ver_todos_shows_the_rest() {
        let rows: Vec<ChildRow> = (1..=8).map(|i| kid(i, 0, i == 2, i != 2)).collect();
        let plan = kids_plan(&rows, false, false).unwrap();
        assert_eq!(plan.rows.len(), 5);
        assert!(plan.rows.contains(&1), "the running one is never hidden");
        assert_eq!(plan.more.as_deref(), Some("Ver todos (8)"));
        let all = kids_plan(&rows, false, true).unwrap();
        assert_eq!(all.rows.len(), 8);
        assert_eq!(all.more.as_deref(), Some("Ver menos"));
    }

    #[test]
    fn hover_slot_follows_the_pointer_without_flicker() {
        assert_eq!(hover_transition(None, 1, true), Some(1));
        assert_eq!(hover_transition(Some(1), 1, false), None);
        // The next row's "entered" arrives before the previous row's "left": the late one is ignored.
        let s = hover_transition(Some(1), 2, true);
        assert_eq!(s, Some(2));
        assert_eq!(hover_transition(s, 1, false), Some(2));
    }

    #[test]
    fn space_keys_unify_spellings_but_never_merge_different_folders() {
        let key = |p: &str| space_key(Path::new(p));
        assert_eq!(key(r"C:\repo"), key("C:/repo"));
        assert_eq!(key(r"C:\repo"), key(r"C:\repo\"));
        assert_eq!(key(r"C:\repo"), key(r"\\?\C:\repo"));
        assert_eq!(key(r"\\server\share\x"), key(r"\\server\share\x\"));
        assert_ne!(key(r"C:\a"), key(r"C:\ab"));
        assert_ne!(key(r"C:\a\b"), key(r"C:\a"));
        assert_ne!(key(r"C:\repo"), key(r"C:\other"));
        if cfg!(windows) {
            assert_eq!(key(r"C:\repo"), key(r"c:\REPO"));
            assert_eq!(key(r"C:\repo"), key(r"\\?\C:\REPO"));
        }
    }

    fn tab(n: u64, icon: panel_api::TabIcon, cwd: &str, project_root: Option<&str>) -> TabInfo {
        TabInfo {
            id: gpui::EntityId::from(n),
            title: "t".into(),
            icon,
            subtitle: None,
            status: None,
            last_activity: None,
            cwd: Some(PathBuf::from(cwd)),
            project_root: project_root.map(PathBuf::from),
            tag: None,
        }
    }

    #[test]
    fn a_terminal_opened_in_a_project_joins_its_chat_space() {
        use panel_api::{Icon, TabIcon};
        // The chat lives in the project folder; the terminal reports its git root spelled another
        // way (`git rev-parse` writes forward slashes and may change the drive's case).
        let infos = [
            tab(
                1,
                TabIcon::Brand("claude".into()),
                r"C:\Proj",
                Some(r"C:\Proj"),
            ),
            tab(2, TabIcon::Kind(Icon::Terminal), "C:/Proj", Some("c:/Proj")),
        ];
        let candidates = vec![PathBuf::from(r"C:\Proj")];
        let fixed = regroup_infos(&infos, &candidates).expect("the roots are normalized");
        let spaces =
            crate::spaces::build_spaces(&fixed, store::GroupBy::Project, &HashMap::new(), &[]);
        assert_eq!(spaces.len(), 1, "one space, not a duplicate: {spaces:?}");
        assert_eq!(spaces[0].tabs, vec![0, 1]);
    }

    #[test]
    fn a_terminal_in_a_project_subfolder_joins_the_project_too() {
        use panel_api::{Icon, TabIcon};
        let infos = [
            tab(
                1,
                TabIcon::Brand("claude".into()),
                r"C:\proj",
                Some(r"C:\proj"),
            ),
            tab(2, TabIcon::Kind(Icon::Terminal), r"C:\proj\src\app", None),
        ];
        let candidates = vec![PathBuf::from(r"C:\proj")];
        let fixed = regroup_infos(&infos, &candidates).expect("the subfolder is attributed");
        let spaces =
            crate::spaces::build_spaces(&fixed, store::GroupBy::Project, &HashMap::new(), &[]);
        assert_eq!(spaces.len(), 1);
        assert_eq!(spaces[0].tabs, vec![0, 1]);
    }

    #[test]
    fn distinct_projects_are_not_merged() {
        use panel_api::{Icon, TabIcon};
        let infos = [
            tab(1, TabIcon::Kind(Icon::Terminal), r"C:\a", Some(r"C:\a")),
            tab(2, TabIcon::Kind(Icon::Terminal), r"C:\b", Some(r"C:\b")),
        ];
        let fixed = regroup_infos(&infos, &[]).unwrap_or_else(|| infos.to_vec());
        let spaces =
            crate::spaces::build_spaces(&fixed, store::GroupBy::Project, &HashMap::new(), &[]);
        assert_eq!(spaces.len(), 2);
    }

    #[test]
    fn selecting_a_terminal_keeps_its_project_as_the_destination() {
        let known = vec![PathBuf::from(r"C:\proj")];
        // The cwd is a subfolder of the project while the git root is the repository above it.
        assert_eq!(
            selection_root(
                Some(Path::new(r"C:\proj\src")),
                Some(Path::new(r"C:\repo")),
                &known
            ),
            Some(space_key(Path::new(r"C:\proj")))
        );
    }
}
