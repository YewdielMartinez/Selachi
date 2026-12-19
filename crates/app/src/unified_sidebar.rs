//! Body of the unified sidebar (preset "Espacios unificados", docs/olas/ola-5.md 5.10): quick
//! actions, a row of panel buttons, the spaces with their tabs nested as rows, and a footer with
//! the usage meter and the settings button. `collapsed` is the icon-only column (Ctrl+B, S class).
//!
//! Only real data is painted: spaces come from the open tabs and the store's favorites, rows from
//! the tabs' own `TabInfo`. Nothing here ticks: the elapsed time is recomputed on render and the
//! only animation is the shark-bars spinner of a tab that is running a command.
//!
//! The long halves live in child modules: [`tabs`] (tab rows and subagent rows), [`spaces`]
//! (headers, add-project, empty state, footer), [`launcher`] (the «Lanzador» block) and [`render`]
//! (the full body and the collapsed column).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    App, Bounds, ClickEvent, Div, Entity, Hsla, IntoElement, Pixels, SharedString, Stateful,
    Transformation, Window, canvas, div, prelude::*, px, radians,
};
use panel_api::{TabId, TabInfo};
use store::ResolvedLayout;
use theme::{Radius, Theme};
use ui_kit::{Icon, IconButton, RowMenu, RowMenus, glass_hover, glass_selected, icon};
use ui_launcher::{Launcher, LauncherAction, RunState, Suggestion};

use crate::menus::{MenuPick, TabMenuFacts};
use crate::projects::Dest;
use crate::rail::RailItem;
use crate::sidebar_view::{Lineage, RowFocus, SidebarEvent, SidebarView, focus_bg, send};
use crate::spaces::Space;
use crate::tab_state::TabFlags;

mod launcher;
mod render;
mod spaces;
mod tabs;
#[cfg(test)]
mod tests;

pub use render::{unified_collapsed, unified_content};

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
    /// Notes under linked projects (Dronte): «Base de datos: <alias> (Dronte)», by project root.
    pub dronte_notes: &'a HashMap<PathBuf, SharedString>,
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
