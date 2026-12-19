//! `TitleBarView`: the 40 px row at the top of the center column (or the zen top bar) as an entity
//! of its own (docs/auditoria-gpui.md H4).
//!
//! It owns what only the bar cares about: the `...` and "all tabs" menus (open / closed), the
//! search of that list and the tab strip's scroll. Everything it paints comes from a
//! [`TitleBarModel`] the shell pushes when something it shows changed; what the user does leaves
//! as a [`TitleBarEvent`].

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, AnyView, Bounds, Context, Entity, EventEmitter, IntoElement, MouseButton, Pixels,
    Point, Render, ScrollHandle, SharedString, Subscription, Window, canvas, div, prelude::*, px,
};
use panel_api::{TabId, TabInfo};
use theme::{Radius, Theme};
use ui_kit::{Icon, IconButton, ListRow, Placement, Popover, TextField, TextFieldEvent, icon};

use crate::paths;
use crate::projects::Known;
use crate::rail::{RailAction, RailItem};
use crate::tab_state::{self, TabFlags};
use crate::titlebar::{
    breadcrumb, group_chip, new_tab_button, tab_pill, title_row, window_controls,
};

/// Narrowest a tab pill gets in the strip.
const TAB_MIN_W: f32 = 96.0;

/// A button of the right side of the bar.
#[derive(Clone, Debug, PartialEq)]
pub enum TitleButton {
    /// The layout popover's trigger.
    Layout,
    /// A right panel or the review tab.
    Panel {
        id: SharedString,
        icon: Icon,
        title: SharedString,
        active: bool,
        action: RailAction,
    },
}

/// Everything the bar paints that comes from the shell.
#[derive(Clone, PartialEq)]
pub struct TitleBarModel {
    pub theme: Theme,
    pub infos: Vec<TabInfo>,
    /// Pinned / preview flags of the tabs that have any.
    pub flags: HashMap<TabId, TabFlags>,
    /// Dronte notice of a tab that got an attachment while not in front: a soft one-shot ring
    /// (`ring_pulse`, only asks for frames while the 1 s animation runs) until the tab is opened.
    pub tab_notice: HashSet<TabId>,
    /// When each of those soft rings started.
    pub tab_pulse: HashMap<TabId, Instant>,
    /// Project groups of the strip that are folded (keys of [`tab_state::StripGroup`]).
    pub folded: HashSet<PathBuf>,
    /// `[tabs] group_by_project`.
    pub group_by_project: bool,
    /// The projects the user added and the recent ones: the list shows those without tabs.
    pub known: Vec<Known>,
    pub active: Option<TabId>,
    pub active_cwd: Option<PathBuf>,
    /// Shell v2: the active tab's title replaces the breadcrumb.
    pub unified_heading: bool,
    pub breadcrumb: bool,
    pub breadcrumb_last_only: bool,
    /// The tab strip is on the bar (tabs on top, or always in XS).
    pub tab_strip: bool,
    pub xs: bool,
    /// The `...` menu with the rail's buttons (XS).
    pub rail_in_menu: bool,
    /// The sidebar is a drawer: the menu lists it.
    pub drawer_sidebar: bool,
    pub drawer_open: bool,
    pub buttons: Vec<TitleButton>,
    pub rail_items: Vec<RailItem>,
    /// The layout popover's content (open exactly when present).
    pub layout_panel: Option<AnyView>,
    /// The window controls close the bar.
    pub with_controls: bool,
    pub pad_left: f32,
    /// Opaque background (the zen bar floats over the terminal).
    pub opaque: bool,
}

/// What the bar asks of the shell.
#[derive(Clone, Debug, PartialEq)]
pub enum TitleBarEvent {
    Select(TabId),
    Close(TabId),
    NewTab,
    ToggleLayout,
    DismissLayout,
    Rail(RailAction),
    /// The «Paneles» button: the picker opens anchored to it. `anchor` is the button's bounds
    /// (window coordinates) when it has been measured.
    Panels {
        anchor: Option<Bounds<Pixels>>,
    },
    ToggleDrawer,
    /// A menu opened or closed (the zen bar stays while one is open).
    MenusChanged,
    /// Right click on a tab pill: its menu.
    TabMenu {
        id: TabId,
        at: Point<Pixels>,
    },
    /// The pin of a pinned pill: unpin it.
    Pin(TabId),
    /// Double click on a preview pill: keep it.
    KeepPreview(TabId),
    /// A project group of the strip folds or unfolds (its key).
    ToggleGroup(PathBuf),
    /// Right click on a project group: the project menu.
    GroupMenu {
        root: PathBuf,
        at: Point<Pixels>,
    },
    /// A project without tabs in the list: a terminal there.
    OpenProject(PathBuf),
}

pub struct TitleBarView {
    model: TitleBarModel,
    menu_open: bool,
    tabs_menu_open: bool,
    tab_scroll: ScrollHandle,
    /// Scroll the strip to the active tab on the next paint (set when a tab opens or is selected).
    scroll_active: Rc<Cell<bool>>,
    /// The search box of the "all tabs" list, created the first time the list opens.
    search: Option<Entity<TextField>>,
    _search_sub: Option<Subscription>,
    /// Bounds of the «Paneles» button, so it opens its picker anchored to it.
    panels_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl EventEmitter<TitleBarEvent> for TitleBarView {}

impl TitleBarView {
    pub fn new(model: TitleBarModel) -> Self {
        Self {
            model,
            menu_open: false,
            tabs_menu_open: false,
            tab_scroll: ScrollHandle::new(),
            scroll_active: Rc::new(Cell::new(false)),
            search: None,
            _search_sub: None,
            panels_bounds: Rc::new(Cell::new(None)),
        }
    }

    /// The «Paneles» button's bounds in the last frame (the picker's anchor).
    pub fn panels_button_bounds(&self) -> Option<Bounds<Pixels>> {
        self.panels_bounds.get()
    }

    pub fn set_model(&mut self, model: TitleBarModel, cx: &mut Context<Self>) {
        if self.model != model {
            self.model = model;
            cx.notify();
        }
    }

    /// The layout popover opened / closed: that is the only field the toggle changes, so the bar
    /// repaints without the shell rebuilding (and pushing) its whole chrome model.
    pub fn set_layout_panel(&mut self, panel: Option<AnyView>, cx: &mut Context<Self>) {
        if self.model.layout_panel != panel {
            self.model.layout_panel = panel;
            cx.notify();
        }
    }

    pub fn menus_open(&self) -> bool {
        self.menu_open || self.tabs_menu_open
    }

    pub fn menu_open(&self) -> bool {
        self.menu_open
    }

    pub fn close_menus(&mut self, cx: &mut Context<Self>) {
        if self.menus_open() {
            self.menu_open = false;
            self.tabs_menu_open = false;
            cx.notify();
        }
    }

    pub fn close_main_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu_open {
            self.menu_open = false;
            cx.notify();
        }
    }

    pub fn close_tabs_menu(&mut self, cx: &mut Context<Self>) {
        if self.tabs_menu_open {
            self.tabs_menu_open = false;
            cx.notify();
        }
    }

    /// The strip scrolls to the active tab the next time it paints.
    pub fn reveal_active(&mut self, cx: &mut Context<Self>) {
        self.scroll_active.set(true);
        cx.notify();
    }

    fn set_menus(&mut self, menu: bool, tabs: bool, cx: &mut Context<Self>) {
        self.menu_open = menu;
        self.tabs_menu_open = tabs;
        cx.emit(TitleBarEvent::MenusChanged);
        cx.notify();
    }

    /// The layout popover's trigger.
    fn layout_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let m = &self.model;
        let me = cx.entity();
        let dismiss = me.clone();
        let open = m.layout_panel.is_some();
        // BottomEnd: the button sits at the right of the titlebar, so the panel grows leftwards
        // from the button's right edge (clamped to the window); in XS it is a bottom sheet.
        //
        // The click is *not* a blind toggle: it asks for the state it just painted (`open`), so if
        // the popover's outside-click dismiss already closed it on this press, the release cannot
        // reopen it (the toggle would have seen `is_open() == false`).
        let popover = Popover::new("layout-pop", &m.theme)
            .open(open)
            .placement(Placement::BottomEnd)
            .padding(0.0)
            .width(ui_layout::PANEL_WIDTH)
            .sheet_when_narrow(true)
            .on_dismiss(move |_, cx| {
                dismiss.update(cx, |_, cx| cx.emit(TitleBarEvent::DismissLayout))
            })
            .trigger({
                // While the dialog is open, a press on its trigger closes it. The button's own
                // click is swallowed by the floating panel's hit testing (it is dead under it), so
                // an overlay sits on top of it only while open: the second press lands here and
                // dismisses, instead of doing nothing.
                let press = me.clone();
                div()
                    .relative()
                    .child(
                        IconButton::new("layout-btn", &m.theme, Icon::Layout)
                            .size(28.0)
                            .active(open)
                            .emphasize_on_hover(true)
                            .tooltip("Layout (Ctrl+Shift+L)")
                            .on_click(move |_, _, cx| {
                                me.update(cx, |_, cx| {
                                    cx.emit(if open {
                                        TitleBarEvent::DismissLayout
                                    } else {
                                        TitleBarEvent::ToggleLayout
                                    })
                                })
                            }),
                    )
                    .when(open, |d| {
                        d.child(div().absolute().inset_0().occlude().on_mouse_down(
                            MouseButton::Left,
                            move |_, _, cx| {
                                press.update(cx, |_, cx| cx.emit(TitleBarEvent::DismissLayout))
                            },
                        ))
                    })
            })
            .children(m.layout_panel.clone());
        div()
            .h_full()
            .flex()
            .flex_col()
            .justify_center()
            .debug_selector(|| "tb-layout".to_string())
            .child(popover)
    }

    /// The `...` menu of XS: the rail's buttons and the sidebar drawer.
    fn rail_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let m = &self.model;
        let me = cx.entity();
        let dismiss = me.clone();
        let mut rows = div().flex().flex_col().w_full();
        if m.drawer_sidebar {
            let v = me.clone();
            rows = rows.child(
                ListRow::new("menu-sidebar", &m.theme)
                    .icon(Icon::Folder)
                    .title("Barra lateral")
                    .selected(m.drawer_open)
                    .on_click(move |_, _, cx| {
                        v.update(cx, |_, cx| cx.emit(TitleBarEvent::ToggleDrawer))
                    }),
            );
        }
        for item in m.rail_items.clone() {
            let RailItem {
                id,
                icon,
                title,
                active,
                action,
            } = item;
            let mut row = ListRow::new(id, &m.theme)
                .icon(icon)
                .title(title)
                .selected(active);
            if let Some(a) = action {
                let v = me.clone();
                // The row reports its bounds so the «Paneles» picker opens anchored to it
                // (the keyboard shortcut still opens it centered).
                let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
                let read = bounds.clone();
                let track = bounds.clone();
                let is_panels = matches!(a, RailAction::Panels);
                row = row.on_click(move |_, _, cx| {
                    let a = a.clone();
                    v.update(cx, |_, cx| {
                        if is_panels {
                            cx.emit(TitleBarEvent::Panels { anchor: read.get() });
                        } else {
                            cx.emit(TitleBarEvent::Rail(a));
                        }
                    })
                });
                let tracked = div().relative().child(row).child(
                    canvas(move |b, _, _| track.set(Some(b)), |_, (), _, _| {})
                        .absolute()
                        .size_full(),
                );
                rows = rows.child(tracked);
            } else {
                rows = rows.child(row);
            }
        }
        let popover = Popover::new("rail-menu", &m.theme)
            .open(self.menu_open)
            .placement(Placement::BottomEnd)
            .padding(4.0)
            .width(240.0)
            .on_dismiss(move |_, cx| {
                dismiss.update(cx, |t, cx| {
                    t.menu_open = false;
                    cx.emit(TitleBarEvent::MenusChanged);
                    cx.notify();
                });
            })
            .trigger(
                IconButton::new("menu-btn", &m.theme, Icon::Dots)
                    .size(28.0)
                    .active(self.menu_open)
                    .emphasize_on_hover(true)
                    .tooltip("Menú")
                    .on_click(move |_, _, cx| {
                        me.update(cx, |t, cx| {
                            let open = !t.menu_open;
                            t.set_menus(open, false, cx);
                        });
                    }),
            )
            .child(rows);
        div()
            .h_full()
            .flex()
            .flex_col()
            .justify_center()
            .child(popover)
    }

    /// Opens the "all tabs" list with the search box focused.
    pub fn open_tabs_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme = self.model.theme;
        let field = match &self.search {
            Some(f) => f.clone(),
            None => {
                let field = cx.new(|cx| TextField::new(theme, cx).placeholder("Buscar pestañas…"));
                self._search_sub = Some(cx.subscribe_in(
                    &field,
                    window,
                    |this, field, ev: &TextFieldEvent, _window, cx| match ev {
                        TextFieldEvent::Changed => cx.notify(),
                        TextFieldEvent::Cancel => this.set_menus(false, false, cx),
                        TextFieldEvent::Submit => {
                            let q = field.read(cx).text().to_string();
                            let first = tab_state::filter_tabs(&this.model.infos, &q)
                                .first()
                                .map(|ix| this.model.infos[*ix].id);
                            if let Some(id) = first {
                                this.tabs_menu_open = false;
                                cx.emit(TitleBarEvent::Select(id));
                                cx.emit(TitleBarEvent::MenusChanged);
                                cx.notify();
                            }
                        }
                        _ => {}
                    },
                ));
                self.search = Some(field.clone());
                field
            }
        };
        field.update(cx, |f, cx| f.set_text("", cx));
        self.set_menus(false, true, cx);
        field.read(cx).focus(window);
    }

    /// Screenshot demo: types `q` in the "all tabs" search box.
    pub fn set_demo_query(&mut self, q: &str, cx: &mut Context<Self>) {
        if let Some(f) = &self.search {
            f.update(cx, |f, cx| f.set_text(q, cx));
        }
        cx.notify();
    }

    #[cfg(test)]
    /// What is typed in the "all tabs" search box ("" while the list was never opened).
    pub fn search_text(&self, cx: &gpui::App) -> String {
        self.search
            .as_ref()
            .map(|f| f.read(cx).text().to_string())
            .unwrap_or_default()
    }

    /// The text of the search box ("" while it does not exist).
    fn query(&self, cx: &Context<Self>) -> String {
        self.search
            .as_ref()
            .map(|f| f.read(cx).text().to_string())
            .unwrap_or_default()
    }

    /// The "all tabs" list: a search box and every tab grouped by project (with its count), then
    /// the listed projects that have no tab open. This is the chevron at the end of the strip.
    fn tabs_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let m = &self.model;
        let c = m.theme.colors;
        let ty = m.theme.typography;
        let me = cx.entity();
        let dismiss = me.clone();
        let query = self.query(cx);
        let hits = tab_state::filter_tabs(&m.infos, &query);
        let pinned = |id: TabId| m.flags.get(&id).is_some_and(|f| f.pinned);
        let all_groups = tab_state::strip_groups(&m.infos, pinned);
        let label = |text: String, count: Option<usize>| {
            div()
                .px(px(8.0))
                .pt(px(8.0))
                .pb(px(2.0))
                .flex()
                .flex_row()
                .gap(px(6.0))
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(text),
                )
                .children(count.map(|n| div().text_color(c.outline).child(n.to_string())))
        };
        let mut list = div()
            .id("tabs-menu-list")
            .flex()
            .flex_col()
            .w_full()
            .max_h(px(340.0))
            .overflow_y_scroll();
        let mut shown = 0usize;
        for g in &all_groups {
            let rows: Vec<usize> = g
                .tabs
                .iter()
                .copied()
                .filter(|t| hits.contains(t))
                .collect();
            if rows.is_empty() {
                continue;
            }
            if !g.headless {
                list = list.child(label(g.name.clone(), Some(g.tabs.len())));
            }
            for ti in rows {
                shown += 1;
                let info = &m.infos[ti];
                let id = info.id;
                let v = me.clone();
                let flags = m.flags.get(&id).copied().unwrap_or_default();
                let mut row = ListRow::new(("alltab", id), &m.theme)
                    .icon(info.icon.icon())
                    .when_some(crate::agents::agent_of(&info.icon), |r, mark| {
                        r.brand(mark.path())
                    })
                    .title(info.title.clone())
                    .selected(Some(id) == m.active)
                    .on_click(move |_, _, cx| {
                        v.update(cx, |t, cx| {
                            t.tabs_menu_open = false;
                            cx.emit(TitleBarEvent::Select(id));
                            cx.emit(TitleBarEvent::MenusChanged);
                        })
                    });
                let mut sub: Vec<String> = Vec::new();
                if flags.pinned {
                    sub.push("Fijada".into());
                }
                if flags.preview {
                    sub.push("Vista previa".into());
                }
                if let Some(s) = info.subtitle.clone() {
                    sub.push(s.to_string());
                }
                if !sub.is_empty() {
                    row = row.subtitle(sub.join(" · "));
                }
                if let Some(st) = info.status {
                    row = row.status(st);
                }
                list = list.child(row);
            }
        }
        // Listed projects with no tab open (so an added project is always reachable from here).
        let open_roots: Vec<PathBuf> = m
            .infos
            .iter()
            .filter_map(crate::grouping::project_key)
            .collect();
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let empty_projects: Vec<&Known> = m
            .known
            .iter()
            .filter(|k| !open_roots.iter().any(|r| paths::same_path(r, &k.path)))
            .filter(|k| {
                let name = crate::grouping::project_name(&k.path).to_lowercase();
                words.iter().all(|w| name.contains(w.as_str()))
            })
            .collect();
        if !empty_projects.is_empty() {
            list = list.child(label("Proyectos sin pestañas".into(), None));
            for (i, k) in empty_projects.into_iter().enumerate() {
                shown += 1;
                let v = me.clone();
                let path = k.path.clone();
                let name = if k.label.trim().is_empty() {
                    crate::grouping::project_name(&k.path)
                } else {
                    k.label.clone()
                };
                list = list.child(
                    ListRow::new(("allproj", i), &m.theme)
                        .icon(Icon::Folder)
                        .title(name)
                        .subtitle(paths::middle_truncate(&k.path.to_string_lossy(), 40))
                        .on_click(move |_, _, cx| {
                            let p = path.clone();
                            v.update(cx, |t, cx| {
                                t.tabs_menu_open = false;
                                cx.emit(TitleBarEvent::OpenProject(p));
                                cx.emit(TitleBarEvent::MenusChanged);
                            })
                        }),
                );
            }
        }
        if shown == 0 {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child(if m.infos.is_empty() {
                        "No hay pestañas abiertas"
                    } else {
                        "Sin resultados"
                    }),
            );
        }
        let total = m.infos.len();
        let body = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(4.0))
            .children(
                self.search
                    .clone()
                    .map(|f| div().px(px(2.0)).pt(px(2.0)).child(f)),
            )
            .child(list);
        let popover = Popover::new("tabs-menu", &m.theme)
            .open(self.tabs_menu_open)
            .placement(Placement::BottomEnd)
            .padding(4.0)
            .width(300.0)
            .sheet_when_narrow(true)
            .on_dismiss(move |_, cx| {
                dismiss.update(cx, |t, cx| {
                    t.tabs_menu_open = false;
                    cx.emit(TitleBarEvent::MenusChanged);
                    cx.notify();
                });
            })
            .trigger(
                IconButton::new("tabs-menu-btn", &m.theme, Icon::ChevronDown)
                    .size(28.0)
                    .active(self.tabs_menu_open)
                    .emphasize_on_hover(true)
                    .tooltip(format!("Todas las pestañas ({total}) · Ctrl+Alt+O"))
                    .on_click(move |_, window, cx| {
                        me.update(cx, |t, cx| {
                            if t.tabs_menu_open {
                                t.set_menus(false, false, cx);
                            } else {
                                t.open_tabs_menu(window, cx);
                            }
                        });
                    }),
            )
            .child(body);
        div()
            .h_full()
            .flex()
            .flex_col()
            .justify_center()
            .child(popover)
    }

    /// An invisible probe laid over the active pill: when the strip was asked to reveal it, it
    /// scrolls just enough to bring the pill into view (the strip is one reflow list, so
    /// `scroll_to_item` has no child to aim at).
    fn active_probe(&self, handle: &ScrollHandle) -> AnyElement {
        let (flag, handle) = (self.scroll_active.clone(), handle.clone());
        canvas(
            move |b, window, _| {
                if flag.replace(false) {
                    let view = handle.bounds();
                    let o = handle.offset();
                    let dx = if b.left() < view.left() {
                        view.left() - b.left()
                    } else if b.right() > view.right() {
                        view.right() - b.right()
                    } else {
                        px(0.0)
                    };
                    if dx != px(0.0) {
                        handle.set_offset(gpui::point(o.x + dx, o.y));
                        window.refresh();
                    }
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    /// The tab pills in a horizontally scrolling strip (never narrower than [`TAB_MIN_W`] each),
    /// with arrows that appear when the tabs overflow. With more than one project the tabs are
    /// grouped: a chip per project (name and count) that folds its tabs away; pinned tabs lead
    /// their group and a preview tab is in italics. Tabs opening, closing or moving glide
    /// (`ReflowList`).
    fn tab_strip(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let m = &self.model;
        let theme = m.theme;
        let c = theme.colors;
        let me = cx.entity();
        let active = m.active;
        let handle = self.tab_scroll.clone();
        let pinned = |id: TabId| m.flags.get(&id).is_some_and(|f| f.pinned);
        let groups = tab_state::strip_groups(&m.infos, pinned);
        let grouped = tab_state::strip_is_grouped(&groups, m.group_by_project);
        // Keyed items: the strip glides when a tab opens, closes or moves (reflow).
        let mut kids: Vec<(SharedString, AnyElement)> = Vec::new();
        for g in &groups {
            let key = g.key();
            let folded = grouped && !g.headless && m.folded.contains(&key);
            if grouped && !g.headless {
                let (toggle, menu) = (me.clone(), me.clone());
                let (tk, root) = (key.clone(), g.root.clone());
                let has_active = g.tabs.iter().any(|t| Some(m.infos[*t].id) == active);
                kids.push((
                    SharedString::from(format!("g:{}", key.to_string_lossy())),
                    div()
                        .flex_none()
                        .on_mouse_down(MouseButton::Right, move |e, _, cx| {
                            cx.stop_propagation();
                            let (root, at) = (root.clone(), e.position);
                            menu.update(cx, |_, cx| cx.emit(TitleBarEvent::GroupMenu { root, at }));
                        })
                        .child(group_chip(
                            &theme,
                            &key.to_string_lossy(),
                            &g.name,
                            g.tabs.len(),
                            folded,
                            has_active,
                            move |_, _, cx| {
                                let k = tk.clone();
                                toggle.update(cx, |_, cx| cx.emit(TitleBarEvent::ToggleGroup(k)))
                            },
                        ))
                        .into_any_element(),
                ));
            }
            for &ti in &g.tabs {
                let info = &m.infos[ti];
                let id = info.id;
                if folded && Some(id) != active {
                    continue;
                }
                let flags = m.flags.get(&id).copied().unwrap_or_default();
                let noticed = m.tab_notice.contains(&id);
                let pulsed_at = m.tab_pulse.get(&id).copied();
                let (s1, s2, s3, s4) = (me.clone(), me.clone(), me.clone(), me.clone());
                let measure = (Some(id) == active).then(|| self.active_probe(&handle));
                kids.push((
                    SharedString::from(format!("t{}", id.as_u64())),
                    div()
                        .flex_none()
                        .relative()
                        .min_w(px(TAB_MIN_W))
                        .children(measure)
                        .on_mouse_down(MouseButton::Right, move |e, _, cx| {
                            cx.stop_propagation();
                            let at = e.position;
                            s4.update(cx, |_, cx| cx.emit(TitleBarEvent::TabMenu { id, at }));
                        })
                        .child(tab_pill(
                            &theme,
                            info,
                            Some(id) == active,
                            flags,
                            move |e, _, cx| {
                                let keep = e.click_count() >= 2;
                                s1.update(cx, |_, cx| {
                                    cx.emit(TitleBarEvent::Select(id));
                                    if keep {
                                        cx.emit(TitleBarEvent::KeepPreview(id));
                                    }
                                })
                            },
                            move |_, _, cx| {
                                s2.update(cx, |_, cx| cx.emit(TitleBarEvent::Close(id)))
                            },
                            move |_, _, cx| s3.update(cx, |_, cx| cx.emit(TitleBarEvent::Pin(id))),
                        ))
                        .when(noticed, |d| {
                            d.child(
                                ui_kit::motion::ring_pulse(pulsed_at, theme.selected_fill())
                                    .rounded(px(10.0)),
                            )
                        })
                        .into_any_element(),
                ));
            }
        }
        let max = f32::from(handle.max_offset().width);
        let offset = f32::from(handle.offset().x);
        let overflow = max > 0.5;
        let pills = div()
            .id("tab-strip")
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .overflow_x_scroll()
            .track_scroll(&handle)
            .child(
                ui_kit::motion::ReflowList::new("tab-strip-reflow")
                    .horizontal()
                    .gap(px(4.0))
                    .flex_none_items()
                    .items(kids),
            );
        // The chevron-right icon, turned half a circle for "previous".
        let arrow = |id: &'static str, left: bool, enabled: bool| {
            let h = handle.clone();
            let me = me.clone();
            let mut glyph = icon(
                Icon::ChevronRight,
                12.0,
                if enabled { c.muted } else { c.outline },
            );
            if left {
                glyph = glyph.with_transformation(gpui::Transformation::rotate(gpui::radians(
                    std::f32::consts::PI,
                )));
            }
            div()
                .id(id)
                .size(px(22.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(Radius::CONTROL))
                .when(enabled, |d| {
                    d.cursor_pointer().hover(move |s| s.bg(c.surface_2))
                })
                .on_click(move |_, _, cx| {
                    if enabled {
                        let o = h.offset();
                        let step = if left { 160.0 } else { -160.0 };
                        let x =
                            (f32::from(o.x) + step).clamp(-f32::from(h.max_offset().width), 0.0);
                        h.set_offset(gpui::point(px(x), o.y));
                        me.update(cx, |_, cx| cx.notify());
                    }
                })
                .child(glyph)
        };
        div()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .children(overflow.then(|| arrow("tabs-left", true, offset < -0.5)))
            .child(pills)
            .children(overflow.then(|| arrow("tabs-right", false, offset > -max + 0.5)))
    }

    /// Left of the titlebar in the unified layout: the active tab's title and, muted, its project
    /// (or the branch when the tab is named after the project).
    fn heading(&self) -> impl IntoElement + use<> {
        let m = &self.model;
        let c = m.theme.colors;
        let ty = m.theme.typography;
        let active = m.active.and_then(|id| m.infos.iter().find(|i| i.id == id));
        let title: SharedString = active.map_or_else(|| "Selachi".into(), |i| i.title.clone());
        let project = active
            .and_then(crate::grouping::project_key)
            .map(|p| crate::grouping::project_name(&p));
        let muted: Option<SharedString> = match (project, active.and_then(|i| i.subtitle.clone())) {
            (Some(p), _) if p != title.as_ref() => Some(p.into()),
            (_, branch) => branch,
        };
        div()
            .min_w_0()
            .flex()
            .flex_row()
            .items_baseline()
            .gap(px(10.0))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_size(px(ty.ui_size_lg))
                    .text_color(c.text)
                    .child(title),
            )
            .children(muted.map(|text| {
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child(text)
            }))
    }

    /// The panel buttons at the right of the titlebar (`layout.titlebar.panel_buttons`).
    fn buttons(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let m = &self.model;
        let me = cx.entity();
        let mut group = div()
            .h_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0));
        for b in &m.buttons {
            match b {
                TitleButton::Layout => group = group.child(self.layout_button(cx)),
                TitleButton::Panel {
                    id,
                    icon: ic,
                    title,
                    active,
                    action,
                } => {
                    let v = me.clone();
                    let action = action.clone();
                    // The picker button reports its bounds so its popover opens anchored to it
                    // (the others toggle a panel and use the plain `Rail` event).
                    let is_panels = matches!(action, RailAction::Panels);
                    let bounds = self.panels_bounds.clone();
                    let read = bounds.clone();
                    let set = bounds.clone();
                    let button =
                        IconButton::new(SharedString::from(format!("tb-{id}")), &m.theme, *ic)
                            .size(28.0)
                            .active(*active)
                            .emphasize_on_hover(true)
                            .tooltip(title.clone())
                            .on_click(move |_, _, cx| {
                                if is_panels {
                                    let anchor = read.get();
                                    v.update(cx, |_, cx| cx.emit(TitleBarEvent::Panels { anchor }));
                                } else {
                                    let a = action.clone();
                                    v.update(cx, |_, cx| cx.emit(TitleBarEvent::Rail(a)));
                                }
                            });
                    let mut slot = div()
                        .relative()
                        .flex_none()
                        .when(is_panels, |d| d.debug_selector(|| "tb-panels".to_string()))
                        .child(button);
                    // Only the «Paneles» button reports its bounds: a shared cell written by every
                    // panel button would end up holding the last one's rect, anchoring the picker
                    // to the wrong button.
                    if is_panels {
                        slot = slot.child(
                            canvas(move |b, _, _| set.set(Some(b)), |_, (), _, _| {})
                                .absolute()
                                .inset_0(),
                        );
                    }
                    group = group.child(slot);
                }
            }
        }
        group
    }
}

impl Render for TitleBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::repaint::bump(crate::repaint::View::TitleBar);
        let me = cx.entity();
        let (theme, pad_left) = (self.model.theme, self.model.pad_left);
        let mut row = title_row(&theme).pl(px(pad_left));
        if self.model.opaque {
            row = row.bg(theme.colors.bg);
        }
        if self.model.unified_heading {
            row = row.child(self.heading());
        } else if self.model.breadcrumb {
            let last_only = self.model.breadcrumb_last_only;
            let detail: SharedString = match &self.model.active_cwd {
                Some(cwd) if last_only => paths::tab_label(cwd).into(),
                Some(cwd) => paths::breadcrumb(cwd).into(),
                None => "~".into(),
            };
            row = row.child(breadcrumb(&theme, detail, last_only));
        }
        if self.model.tab_strip {
            row = row.child(self.tab_strip(cx));
            if self.model.xs || self.model.infos.len() > 1 || !self.model.known.is_empty() {
                row = row.child(self.tabs_menu(cx));
            }
            let v = me;
            row = row.child(new_tab_button(&theme, move |_, _, cx| {
                v.update(cx, |_, cx| cx.emit(TitleBarEvent::NewTab))
            }));
        }
        row = row.child(div().flex_1()).child(self.buttons(cx));
        if self.model.rail_in_menu {
            row = row.child(self.rail_menu(cx));
        }
        if self.model.with_controls {
            row = row.child(window_controls(&theme, window.is_maximized()));
        } else {
            row = row.pr(px(8.0));
        }
        row
    }
}

impl TitleBarModel {
    /// An empty bar: the shell pushes the real model on its first sync.
    pub fn blank(theme: Theme) -> Self {
        Self {
            theme,
            infos: Vec::new(),
            flags: HashMap::new(),
            tab_notice: HashSet::new(),
            tab_pulse: HashMap::new(),
            folded: HashSet::new(),
            group_by_project: true,
            known: Vec::new(),
            active: None,
            active_cwd: None,
            unified_heading: false,
            breadcrumb: false,
            breadcrumb_last_only: false,
            tab_strip: false,
            xs: false,
            rail_in_menu: false,
            drawer_sidebar: false,
            drawer_open: false,
            buttons: Vec::new(),
            rail_items: Vec::new(),
            layout_panel: None,
            with_controls: false,
            pad_left: 0.0,
            opaque: false,
        }
    }
}
