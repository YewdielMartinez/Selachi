//! The right card, the panel hosts (sidebar / main / bottom), their headers and the move menu.
//! Moved out of `render.rs`.

use super::*;
use crate::app_shell::layout::{BOTTOM_HOST_MAX, BOTTOM_HOST_MIN, SIDEBAR_HOST_MAX, SIDEBAR_HOST_MIN, zone_key};
use crate::titlebar::window_controls;
use ui_kit::{Align, Button, Card, Icon, IconButton, Positioned, ResizablePane, icon};

/// What picking a tab of a host strip does: the Main area's «Terminal» pseudo-tab brings the panes
/// back, a panel tab activates that panel. Only panel tabs are closable.
#[derive(Clone)]
enum HostTabPick {
    Panel(PanelId),
    Terminal,
}

impl AppShell {
    /// The header bar shared by the right card and the Sidebar / Main / Bottom hosts: title and
    /// icon (when known), a spacer, the caller's own buttons (`actions`) and, always last, the
    /// window controls on the right when this zone is the outermost one. A thin separator keeps
    /// the panel's buttons distinct from the window controls.
    fn panel_header(
        &self,
        title: Option<(SharedString, Icon)>,
        window: &Window,
        with_controls: bool,
        actions: Vec<AnyElement>,
    ) -> Div {
        let c = self.theme.colors;
        let ty = self.theme.typography;
        let mut header = div()
            .h(px(TITLEBAR_H))
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .pl(px(GUTTER + 6.0))
            .window_control_area(gpui::WindowControlArea::Drag)
            .text_size(px(ty.ui_size_md))
            .text_color(c.muted);
        if let Some((title, ic)) = title {
            // one row, cut with an ellipsis: a title squeezed by the window controls used to
            // wrap into two lines of the panel title bar
            header = header.child(icon(ic, 16.0, c.muted)).child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(title),
            );
        }
        header = header.child(div().flex_1());
        let has_actions = !actions.is_empty();
        for action in actions {
            header = header.child(action);
        }
        if with_controls {
            // The panel's own buttons sit before the window controls, with a hairline between
            // them so the panel close is not confused with the far-right window close.
            if has_actions {
                header = header.child(
                    div()
                        .w(px(1.0))
                        .h(px(14.0))
                        .flex_none()
                        .bg(c.outline_soft),
                );
            }
            header = header.child(window_controls(&self.theme, window.is_maximized()));
        }
        header
    }

    /// The right panel: header (title, window controls) and the provider's view. `overlay`: it is
    /// the S overlay / XS drawer (no resize handle, near-opaque glass).
    pub(super) fn right_card(
        &self,
        window: &Window,
        with_controls: bool,
        m: Metrics,
        overlay: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The docked right zone can host several panels (tabs), like the other hosts. The
        // drawer/overlay path stays single-panel (`self.right`).
        if !overlay && self.panel_hosts.has_any(PanelZone::Right) {
            return self.zone_host_card(PanelZone::Right, with_controls, window, cx);
        }
        let c = self.theme.colors;
        let ty = self.theme.typography;
        let tint = if overlay {
            Some(self.overlay_bg())
        } else {
            self.glass(&self.eff.layout)
        };
        let registry_info = self.right.as_ref().and_then(|r| {
            cx.try_global::<PanelRegistry>()
                .and_then(|reg| reg.get(&r.id))
                .map(|p| (p.title(), p.icon()))
        });
        let header = self.panel_header(registry_info, window, with_controls, Vec::new());
        let is_tree = self
            .right
            .as_ref()
            .is_some_and(|r| r.id.as_str() == ui_viewer::FILES_PANEL_ID);
        let body: AnyElement = match &self.right {
            Some(RightPanel { view: Some(v), .. }) if is_tree => div()
                .relative()
                .size_full()
                .child(v.clone())
                .child(self.viewer_drop_zone("tree-drop", Radius::MD, cx))
                .into_any_element(),
            Some(RightPanel { view: Some(v), .. }) => v.clone().into_any_element(),
            Some(RightPanel { id, view: None, .. }) => Card::new(&self.theme)
                .p_4()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_color(c.text)
                        .text_size(px(ty.ui_size_md))
                        .child("Panel no disponible"),
                )
                .child(
                    div()
                        .text_color(c.muted)
                        .text_size(px(ty.ui_size_sm))
                        .child(format!("«{}» no está registrado.", id.as_str())),
                )
                .into_any_element(),
            None => div().into_any_element(),
        };
        let mut col = div().size_full().flex().flex_col().child(header);
        if let Some(t) = tint {
            col = col.bg(t);
        }
        col.child(
            div()
                .flex_1()
                .min_h_0()
                .mb(px(m.margin))
                .mr(px(m.margin))
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .rounded(px(Radius::MD))
                        .when(tint.is_none(), |d| d.bg(c.surface_1))
                        .overflow_hidden()
                        // The zone's keyboard focus (F6): a container, never a tab stop itself.
                        .track_focus(&self.chrome.right_focus)
                        .child(body),
                ),
        )
        .into_any_element()
    }

    /// One panel host (Sidebar / Main / Bottom): the shared header with its close / move buttons,
    /// a tab strip when several panels share the zone, and the active panel's view. An empty zone
    /// paints nothing at all, so there is no empty gap and no idle work.
    fn zone_host_card(
        &self,
        zone: PanelZone,
        with_controls: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hosts = &self.panel_hosts;
        let ids = hosts.ids(zone);
        if ids.is_empty() {
            return div().into_any_element();
        }
        let active = hosts.active_id(zone).unwrap_or_else(|| ids[0].clone());
        let view = hosts.active_view(zone);
        let registry = cx.try_global::<PanelRegistry>();
        let info_of = |id: &PanelId| {
            registry
                .as_ref()
                .and_then(|r| r.get(id))
                .map(|p| (p.title(), p.icon()))
        };
        let active_info = info_of(&active);
        let title = active_info
            .clone()
            .map(|(t, _)| t)
            .unwrap_or_else(|| SharedString::from(active.as_str().to_owned()));
        let (icon, tab_items) = {
            let icon = active_info.map_or(Icon::Layers, |(_, i)| i);
            let tab_items = if ids.len() > 1 {
                let active_ix = ids.iter().position(|i| i == &active).unwrap_or(0);
                let items: Vec<ui_kit::TabItem> = ids
                    .iter()
                    .map(|id| {
                        let (title, ic) = info_of(id)
                            .map(|(t, i)| (t, Some(i)))
                            .unwrap_or_else(|| (SharedString::from(id.as_str().to_owned()), None));
                        let mut item = ui_kit::TabItem::new(title);
                        if let Some(i) = ic {
                            item = item.icon(i);
                        }
                        item
                    })
                    .collect();
                Some((active_ix, items))
            } else {
                None
            };
            (icon, tab_items)
        };
        let c = self.theme.colors;

        let header = self.panel_host_header(zone, &active, title, icon, with_controls, window, cx);

        let mut col = div()
            .id(ElementId::Name(
                format!("panel-host-{}", zone_key(zone)).into(),
            ))
            .debug_selector(|| format!("panel-host-{}", zone_key(zone)))
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .rounded(px(Radius::MD))
            .bg(c.surface_0)
            .overflow_hidden()
            .child(header);

        if let Some((active_ix, items)) = tab_items {
            col = col.child(self.panel_host_tabs(zone, ids, active_ix, items, cx));
        }

        let body = self.panel_host_body(zone, &active, view, cx);
        col.child(
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .child(body),
        )
        .into_any_element()
    }


    /// The shared header of a panel host plus its move / close buttons. The panel's own buttons
    /// come before the window controls (`panel_header` always paints the controls last).
    #[allow(clippy::too_many_arguments)]
    fn panel_host_header(
        &self,
        zone: PanelZone,
        active: &PanelId,
        title: SharedString,
        icon: Icon,
        with_controls: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.theme;

        let move_shell = cx.entity();
        let move_id = active.clone();
        let move_btn: AnyElement = div()
            .flex_none()
            .debug_selector(|| format!("panel-move-{}", zone_key(zone)))
            .child(
                IconButton::new(
                    format!("panel-move-{}", zone_key(zone)),
                    &theme,
                    Icon::Layers,
                )
                .size(24.0)
                .icon_size(14.0)
                .tooltip("Mover a…")
                .on_click(move |e, window, cx| {
                    let anchor = Bounds::new(e.position(), gpui::size(px(0.0), px(0.0)));
                    move_shell.update(cx, |s, cx| {
                        s.open_panel_move_menu(move_id.clone(), zone, anchor, window, cx)
                    });
                }),
            )
            .into_any_element();

        let close_shell = cx.entity();
        let close_id = active.clone();
        let close: AnyElement = div()
            .flex_none()
            .debug_selector(|| format!("panel-close-{}", zone_key(zone)))
            .child(
                IconButton::new(
                    format!("panel-close-{}", zone_key(zone)),
                    &theme,
                    Icon::Close,
                )
                .size(24.0)
                .icon_size(12.0)
                .tooltip("Cerrar el panel")
                .on_click(move |_, _, cx| {
                    close_shell.update(cx, |s, cx| {
                        s.close_panel_in(zone, &close_id, cx)
                    });
                }),
            )
            .into_any_element();

        self.panel_header(
            Some((title, icon)),
            window,
            with_controls,
            vec![move_btn, close],
        )
    }

    /// The tab strip shown when several panels share a host. Every tab carries its own close mark
    /// (visible on the active tab or while hovering it) and closes on a middle click, so the user
    /// can drop a panel without going through the header's X.
    fn panel_host_tabs(
        &self,
        zone: PanelZone,
        ids: Vec<PanelId>,
        active_ix: usize,
        items: Vec<ui_kit::TabItem>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let shell = cx.entity();
        let key = format!("host-tab-{}", zone_key(zone));
        let mut row = div()
            .id(ElementId::Name(
                format!("host-tabs-{}", zone_key(zone)).into(),
            ))
            .debug_selector(|| format!("host-tabs-{}", zone_key(zone)))
            .px(px(6.0))
            .pb(px(4.0))
            .flex_none()
            .overflow_hidden()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .text_size(px(theme.typography.ui_size_sm));
        for (ix, (id, item)) in ids.into_iter().zip(items).enumerate() {
            row = row.child(host_tab_el(
                &theme,
                zone,
                &key,
                ix,
                HostTabPick::Panel(id),
                item.label,
                item.icon,
                ix == active_ix,
                shell.clone(),
            ));
        }
        row.into_any_element()
    }

    /// The active panel's view (or the "Panel no disponible" stand-in).
    fn panel_host_body(
        &self,
        zone: PanelZone,
        active: &PanelId,
        view: Option<AnyView>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ty = self.theme.typography;
        let c = self.theme.colors;
        // Cached: a panel repaints when it (or an entity it read) notifies, not on every shell
        // frame. Without it a busy panel (git with 100+ rows) was rebuilt on each terminal tick.
        match view.map(|v| v.cached(StyleRefinement::default().size_full())) {
            Some(v) => {
                if zone == PanelZone::Right && active.as_str() == ui_viewer::FILES_PANEL_ID {
                    div()
                        .relative()
                        .size_full()
                        .child(v)
                        .child(self.viewer_drop_zone("tree-drop", Radius::MD, cx))
                        .into_any_element()
                } else {
                    v.into_any_element()
                }
            }
            None => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child("Panel no disponible")
                .into_any_element(),
        }
    }

    /// The centre column with the Main host as a tab of the area: a strip with «Terminal» plus a
    /// tab per main-zone panel; picking a panel replaces the panes, «Terminal» brings them back.
    pub(super) fn main_area(&self, panes: AnyElement, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let hosts = &self.panel_hosts;
        let ids = hosts.ids(PanelZone::Main);
        if ids.is_empty() {
            return panes;
        }
        let show_terminal = hosts.show_terminal(PanelZone::Main);
        let active = hosts.active_id(PanelZone::Main);
        let theme = self.theme;
        let c = theme.colors;
        let shell = cx.entity();
        let registry = cx.try_global::<PanelRegistry>();
        let info_of = |id: &PanelId| {
            registry
                .as_ref()
                .and_then(|r| r.get(id))
                .map(|p| (p.title(), p.icon()))
        };

        let mut strip = div()
            .id("main-zone-strip")
            .debug_selector(|| "main-zone-strip".to_string())
            .flex_none()
            .px(px(6.0))
            .pb(px(4.0))
            .bg(c.surface_0)
            .rounded(px(Radius::MD))
            .mb(px(4.0))
            .overflow_hidden()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .text_size(px(theme.typography.ui_size_sm));
        strip = strip.child(host_tab_el(
            &theme,
            PanelZone::Main,
            "main-zone-tab",
            0,
            HostTabPick::Terminal,
            SharedString::from("Terminal"),
            Some(Icon::Terminal),
            show_terminal,
            shell.clone(),
        ));
        for (ix, id) in ids.iter().enumerate() {
            let (title, ic) = info_of(id)
                .map(|(t, i)| (t, Some(i)))
                .unwrap_or_else(|| (SharedString::from(id.as_str().to_owned()), None));
            strip = strip.child(host_tab_el(
                &theme,
                PanelZone::Main,
                "main-zone-tab",
                ix + 1,
                HostTabPick::Panel(id.clone()),
                title,
                ic,
                !show_terminal && active.as_ref() == Some(id),
                shell.clone(),
            ));
        }

        let content: AnyElement = if show_terminal {
            panes
        } else {
            self.zone_host_card(PanelZone::Main, false, window, cx)
        };
        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(strip)
            .child(div().flex_1().min_h_0().min_w_0().flex().child(content))
            .into_any_element()
    }

    /// Adds the Bottom host under the centre content with the shared `Resizable` split (min/max
    /// ratios, double click resets to the session ratio). Nothing when the zone is empty.
    pub(super) fn with_bottom_host(
        &self,
        center: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The centre always sits under this split, host or not: GPUI keys element state by the
        // path of components, so the centre must not change its path when the first panel arrives.
        // An empty zone is a split with one pane (no splitter; the centre fills it).
        let occupied = self.panel_hosts.has_any(PanelZone::Bottom);
        let b = self.panel_hosts.bottom_ratio();
        let theme = self.theme;
        let shell = cx.entity();
        let on_resize = move |ratios: Vec<f32>, _: &mut Window, cx: &mut App| {
            let Some(&r) = ratios.get(1) else { return };
            shell.update(cx, |s, cx| {
                if (s.panel_hosts.bottom_ratio() - r).abs() > 1e-4 {
                    s.panel_hosts.set_bottom_ratio(r);
                    s.mark_session_dirty(cx);
                    s.refresh(cx);
                }
            });
        };
        // The pane wraps its content in a plain (non-flex) box, so the centre's `flex_1` would
        // collapse to its content height: give it a flex row to stretch in, like before the split.
        let center = div().size_full().min_h_0().min_w_0().flex().child(center);
        let mut panes = vec![
            ResizablePane::new(center)
                .min_ratio(1.0 - BOTTOM_HOST_MAX)
                .max_ratio(1.0 - BOTTOM_HOST_MIN),
        ];
        let ratios = if occupied {
            let host = div()
                .h_full()
                .w_full()
                .min_h_0()
                .pt(px(4.0))
                .child(self.zone_host_card(PanelZone::Bottom, false, window, cx));
            panes.push(
                ResizablePane::new(host)
                    .min_ratio(BOTTOM_HOST_MIN)
                    .max_ratio(BOTTOM_HOST_MAX),
            );
            vec![1.0 - b, b]
        } else {
            vec![1.0]
        };
        use ui_kit::{Resizable, SplitDirection};
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .h_full()
            .flex()
            .child(
                Resizable::new("split-bottom-host", &theme, ratios)
                    .direction(SplitDirection::Vertical)
                    .panes(panes)
                    .on_resize(on_resize),
            )
            .into_any_element()
    }

    /// Adds the Sidebar host next to the tree with the shared `Resizable` split. Nothing when the
    /// zone is empty (the centre keeps all the width).
    pub(super) fn with_sidebar_host(
        &self,
        center: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Same as the bottom host: the centre always sits under this split (one pane while the
        // zone is empty), so its element path does not change when the first panel arrives.
        let occupied = self.panel_hosts.has_any(PanelZone::Sidebar);
        let s = self.panel_hosts.sidebar_ratio();
        let theme = self.theme;
        let shell = cx.entity();
        let on_resize = move |ratios: Vec<f32>, _: &mut Window, cx: &mut App| {
            let Some(&r) = ratios.first() else { return };
            shell.update(cx, |s, cx| {
                if (s.panel_hosts.sidebar_ratio() - r).abs() > 1e-4 {
                    s.panel_hosts.set_sidebar_ratio(r);
                    s.mark_session_dirty(cx);
                    s.refresh(cx);
                }
            });
        };
        let mut panes = Vec::with_capacity(2);
        let ratios = if occupied {
            let host = div()
                .h_full()
                .min_w_0()
                .pr(px(4.0))
                .child(self.zone_host_card(PanelZone::Sidebar, false, window, cx));
            panes.push(
                ResizablePane::new(host)
                    .min_ratio(SIDEBAR_HOST_MIN)
                    .max_ratio(SIDEBAR_HOST_MAX),
            );
            vec![s, 1.0 - s]
        } else {
            vec![1.0]
        };
        panes.push(
            ResizablePane::new(center)
                .min_ratio(1.0 - SIDEBAR_HOST_MAX)
                .max_ratio(1.0 - SIDEBAR_HOST_MIN),
        );
        use ui_kit::{Resizable, SplitDirection};
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .child(
                Resizable::new("split-sidebar-host", &theme, ratios)
                    .direction(SplitDirection::Horizontal)
                    .panes(panes)
                    .on_resize(on_resize),
            )
            .into_any_element()
    }

    /// The "move to…" menu opened from a host header: the zones the provider allows, except the
    /// one it is in. Esc or a click outside closes it.
    pub(super) fn panel_move_menu(&self, _window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self
            .panel_hosts
            .move_menu
            .borrow()
            .as_ref()
            .map(|m| (m.id.clone(), m.zone, m.anchor, m.focus.clone()))?;
        let (id, from, anchor, focus) = menu;
        let zones = cx
            .try_global::<PanelRegistry>()
            .and_then(|r| r.get(&id))
            .map(|p| p.allowed_zones().to_vec())
            .unwrap_or_default();
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let shell = cx.entity();
        let mut any = false;
        let mut list = div().flex().flex_col().gap(px(2.0)).w(px(210.0));
        for zone in zones.into_iter().filter(|z| *z != from) {
            any = true;
            let pick = shell.clone();
            let pick_id = id.clone();
            list = list.child(
                Button::ghost(
                    format!("move-to-{}", zone_key(zone)),
                    &theme,
                    panel_api::zone_label(zone),
                )
                .on_click(move |_, window, cx| {
                    pick.update(cx, |s, cx| {
                        s.close_panel_move_menu(cx);
                        s.move_panel(pick_id.clone(), zone, window, cx);
                    });
                }),
            );
        }
        if !any {
            list = list.child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child("No hay otra zona"),
            );
        }
        let card = Card::new(&theme)
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .px(px(8.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child("Mover a"),
            )
            .child(list);
        let panel = Positioned::new(anchor)
            .preferred_side(ui_kit::Side::Bottom)
            .align(Align::Start)
            .offset(px(4.0))
            .margin(px(8.0))
            .flip(true)
            .clamp(true)
            .child(card);
        Some(
            div()
                .id("panel-move-layer")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    shell.update(cx, |s, cx| s.close_panel_move_menu(cx));
                })
                .child(
                    div()
                        .track_focus(&focus)
                        .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, _, cx| {
                            if e.keystroke.key == "escape" {
                                this.close_panel_move_menu(cx);
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(panel),
                )
                .into_any_element(),
        )
    }

    /// The "close this tab?" prompt.
    pub(super) fn confirm_overlay(
        &self,
        why: &SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = self.theme.colors;
        let ty = self.theme.typography;
        let shell = cx.entity();
        let cancel = shell.clone();
        let id = self.prompts.confirm_close.as_ref().map(|(id, _)| *id);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.0,
                a: 0.4,
            })
            .child(
                Card::new(&self.theme)
                    .radius(Radius::MD)
                    .p_4()
                    .w(px(380.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_lg))
                            .text_color(c.text)
                            .child("¿Cerrar la pestaña?"),
                    )
                    .child(
                        div()
                            .text_size(px(ty.ui_size_md))
                            .text_color(c.muted)
                            .child(why.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                Button::ghost("confirm-cancel", &self.theme, "Cancelar").on_click(
                                    move |_, _, cx| {
                                        cancel.update(cx, |s, cx| {
                                            s.prompts.confirm_close = None;
                                            s.refresh(cx);
                                        });
                                    },
                                ),
                            )
                            .child(
                                Button::primary("confirm-close", &self.theme, "Cerrar").on_click(
                                    move |_, window, cx| {
                                        if let Some(id) = id {
                                            shell.update(cx, |s, cx| s.close_tab(id, window, cx));
                                        }
                                    },
                                ),
                            ),
                    ),
            )
    }
}

/// One tab of a host strip: icon, label and, for a panel, its own close mark (shown on the active
/// tab or while hovering it) plus a middle-click that also closes it. `key` namespaces the element
/// ids of the strip (one per zone, plus the Main area's outer strip).
#[allow(clippy::too_many_arguments)]
fn host_tab_el(
    theme: &Theme,
    zone: PanelZone,
    key: &str,
    ix: usize,
    pick: HostTabPick,
    title: SharedString,
    ic: Option<Icon>,
    active: bool,
    shell: Entity<AppShell>,
) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    let fg = if active {
        theme.on_selected()
    } else {
        c.muted
    };
    let label = match &pick {
        HostTabPick::Panel(id) => id.as_str().to_owned(),
        HostTabPick::Terminal => "terminal".to_owned(),
    };
    let group = SharedString::from(format!("{key}-hover-{ix}"));
    let mut el = div()
        .id(ElementId::Name(format!("{key}-{ix}").into()))
        .debug_selector({
            let selector = format!("{key}-{label}");
            move || selector
        })
        .group(group.clone())
        .relative()
        .h(px(28.0))
        .flex()
        .flex_shrink()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .px(px(10.0))
        .rounded_full()
        .cursor_pointer()
        .text_size(px(ty.ui_size_sm))
        .text_color(fg)
        .whitespace_nowrap()
        .when(active, |d| d.bg(theme.selected_fill()))
        .when(!active, |d| {
            d.hover(move |s| s.bg(c.surface_2))
                .active(move |s| s.bg(c.surface_3))
        });
    if let Some(ic) = ic {
        el = el.child(icon(ic, 16.0, fg));
    }
    el = el.child(
        div()
            .min_w(px(0.0))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(title),
    );
    match pick {
        HostTabPick::Terminal => {
            el = el.on_click(move |_, _, cx| {
                shell.update(cx, |s, cx| {
                    s.panel_hosts.set_show_terminal(PanelZone::Main, true);
                    s.refresh(cx);
                });
            });
        }
        HostTabPick::Panel(id) => {
            let close = div()
                .id(ElementId::Name(format!("{key}-close-{ix}").into()))
                .debug_selector({
                    let selector = format!("{key}-close-{label}");
                    move || selector
                })
                .size(px(18.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(Radius::CHIP))
                .cursor_pointer()
                // Only the active tab shows the mark at rest; hovering the tab reveals it too.
                .opacity(if active { 1.0 } else { 0.0 })
                .group_hover(group, |s| s.opacity(1.0))
                .hover(move |s| s.bg(c.surface_4))
                .tooltip(ui_kit::Tooltip::text(theme, "Cerrar la pestaña"))
                .on_click({
                    let shell = shell.clone();
                    let id = id.clone();
                    move |_, _, cx| {
                        cx.stop_propagation();
                        shell.update(cx, |s, cx| s.close_panel_in(zone, &id, cx));
                    }
                })
                .child(icon(Icon::Close, 10.0, c.muted));
            let mid_shell = shell.clone();
            let mid_id = id.clone();
            let sel_shell = shell;
            let sel_id = id;
            el = el
                .on_mouse_down(MouseButton::Middle, move |_, _, cx| {
                    mid_shell.update(cx, |s, cx| s.close_panel_in(zone, &mid_id, cx));
                })
                .on_click(move |_, window, cx| {
                    sel_shell.update(cx, |s, cx| {
                        s.activate_hosted_panel(zone, &sel_id, window, cx)
                    });
                })
                .child(close);
        }
    }
    el.into_any_element()
}
