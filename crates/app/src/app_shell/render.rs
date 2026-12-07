//! Painting the shell. Everything here only *reads* the shell: no state changes, no tasks, no
//! database (those live in the event handlers; see the module docs of `app_shell`).

use super::*;
use crate::app_shell::layout::{
    BOTTOM_HOST_MAX, BOTTOM_HOST_MIN, PanelsUi, SIDEBAR_HOST_MAX, SIDEBAR_HOST_MIN, zone_key,
};
use crate::hint::hint_card;
use crate::rail::rail;
use crate::status_bar::bar_height;
use crate::titlebar::{title_row, window_controls};
use ui_kit::{Align, Button, Card, Icon, IconButton, Positioned, ResizablePane, icon};

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::repaint::bump(crate::repaint::View::Shell);
        ui_doctor::count_render("Shell");
        if let Some(ob) = self.onboarding_view() {
            return self.onboarding_root(ob, window).into_any_element();
        }
        self.shell_root(window, cx)
    }
}

/// The title bar as a cached child: it repaints when it is notified, not on every shell render.
fn cached_titlebar(view: &Entity<TitleBarView>) -> AnyView {
    AnyView::from(view.clone()).cached(StyleRefinement::default().w_full().h(px(TITLEBAR_H)))
}

impl AppShell {
    /// The first-run wizard, with our own window controls (the system titlebar is hidden).
    fn onboarding_root(
        &self,
        ob: Entity<ui_onboarding::OnboardingView>,
        window: &Window,
    ) -> impl IntoElement + use<> {
        let theme = self.theme;
        let c = theme.colors;
        div()
            .id("onboarding-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(c.bg)
            .text_color(c.text)
            .font_family(theme.typography.ui_family)
            .child(
                title_row(&theme)
                    .child(div().flex_1())
                    .child(window_controls(&theme, window.is_maximized())),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(ob),
            )
    }

    /// Wraps `content` in a zone of animated size. With no transition (or equal sizes) it is a
    /// plain fixed-size box; otherwise the box animates `from -> to` while the content keeps its
    /// final size and is clipped, so nothing reflows during the 200 ms.
    fn zone(
        &self,
        name: &'static str,
        horizontal: bool,
        from: f32,
        to: f32,
        content: impl IntoElement,
    ) -> AnyElement {
        let animate = self.anim.transition.is_some() && (from - to).abs() > 0.5;
        // The content is always laid out at its *target* size (the old size only when the zone is
        // going away): the new content shows immediately and never reflows or swaps at the end;
        // only the clipping box moves (SHEET easing, no overshoot).
        let full = if animate && to <= 0.5 { from } else { to };
        let inner = if horizontal {
            div().w(px(full)).h_full().flex_none().child(content)
        } else {
            div().h(px(full)).w_full().flex_none().child(content)
        };
        let outer = div().flex_none().overflow_hidden().child(inner);
        let outer = if horizontal {
            outer.h_full()
        } else {
            outer.w_full()
        };
        // Always the same element (no animation wrapper that comes and goes): the size is computed
        // for this frame. A wrapper re-keys its whole subtree when it appears or disappears, which
        // re-mounts the rail or the status bar and restarts their own animations.
        let size = match &self.anim.transition {
            Some(t) if animate => transition_size(from, to, t.elapsed),
            _ => to,
        };
        let outer = if horizontal {
            outer.w(px(size))
        } else {
            outer.h(px(size))
        };
        ui_kit::layout_probe::mark(outer, ui_kit::layout_probe::BoxKind::Region, name, false)
            .into_any_element()
    }

    fn pane_header(&self, info: &TabInfo) -> impl IntoElement + use<> {
        let c = self.theme.colors;
        let ty = self.theme.typography;
        div()
            .h(px(22.0))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(4.0))
            .text_size(px(ty.ui_size_sm))
            .text_color(c.muted)
            .child(crate::agents::lead_icon(&info.icon, 14.0, c.muted))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(info.title.clone()),
            )
            .children(
                info.subtitle
                    .clone()
                    .map(|s| div().text_color(c.outline).child(s)),
            )
            .child(div().flex_1())
            .children(
                info.status
                    .map(|s| ui_kit::StatusGlyph::new(&self.theme, s)),
            )
    }

    /// One pane: a floating card hosting a tab (or an empty-pane prompt).
    fn pane(
        &self,
        ix: usize,
        infos: &[TabInfo],
        m: Metrics,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = self.theme.colors;
        let ty = self.theme.typography;
        let multi = pane_count(self.eff.layout.splits) > 1;
        let focused = self.splits.panes.focused() == ix;
        let shell = cx.entity();
        let tab = self.splits.panes.panes()[ix];
        let card = div()
            .id(("pane", ix))
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .px(px(m.pad_x))
            .py(px(m.pad_y))
            .rounded(px(Radius::MD))
            .bg(c.surface_0)
            .border_1()
            .border_color(if multi && focused {
                hsla(c.accent).opacity(0.55)
            } else {
                hsla(c.surface_0)
            })
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, {
                let shell = shell.clone();
                move |_, window, cx| shell.update(cx, |s, cx| s.focus_pane(ix, window, cx))
            });
        match tab.and_then(|id| self.slot(id).map(|s| (id, s))) {
            Some((id, slot)) => {
                let info = infos.iter().find(|i| i.id == id);
                let is_viewer = slot.handle.downcast::<ViewerTab>().is_some();
                let drop = is_viewer.then(|| self.viewer_drop_zone("viewer-drop", Radius::MD, cx));
                card.relative()
                    .children(multi.then(|| info.map(|i| self.pane_header(i))).flatten())
                    .child(slot.handle.content(cx))
                    .children(drop)
            }
            // While a session waits for the chat hub the panes stay blank (no "empty pane" prompt).
            None if self.session.read(cx).restore_pending() => card,
            // The last tab was closed: the app stays and offers the ways to start again.
            None if self.tabs.is_empty() && ix == 0 => card.child(self.empty_state(cx)),
            None => card.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child("Panel vacío")
                    .child(
                        Button::tonal(format!("pane-new-{ix}"), &self.theme, "Nueva terminal")
                            .icon(ui_kit::Icon::Plus)
                            .on_click(move |_, window, cx| {
                                shell.update(cx, |s, cx| {
                                    s.focus_pane(ix, window, cx);
                                    s.new_tab_here(window, cx);
                                });
                            }),
                    ),
            ),
        }
    }

    /// The split area, laid out as `layout.splits` with `mk_ui::Resizable`: real splitters
    /// (drag, keyboard, double-click reset) instead of the old home-made gutters.
    fn pane_area(
        &self,
        infos: &[TabInfo],
        m: Metrics,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        use ui_kit::{Resizable, ResizablePane, SplitDirection};

        let (rx, ry) = (
            clamp_ratio(self.splits.ratio_x),
            clamp_ratio(self.splits.ratio_y),
        );
        let bounds = self.splits.bounds.clone();
        let tracker = canvas(move |b, _, _| bounds.set(b), |_, (), _, _| {})
            .absolute()
            .size_full();
        let theme = self.theme;
        let min = crate::splits::MIN_RATIO;
        let max = 1.0 - min;

        let shell_x = cx.entity();
        let on_x = move |ratios: Vec<f32>, _: &mut Window, cx: &mut App| {
            let Some(&r) = ratios.first() else { return };
            let r = clamp_ratio(r);
            shell_x.update(cx, |s, cx| {
                if (s.splits.ratio_x - r).abs() > 1e-4 {
                    s.splits.ratio_x = r;
                    s.mark_session_dirty(cx);
                    s.refresh(cx);
                }
            });
        };
        let shell_x2 = cx.entity();
        let on_x2 = move |ratios: Vec<f32>, _: &mut Window, cx: &mut App| {
            let Some(&r) = ratios.first() else { return };
            let r = clamp_ratio(r);
            shell_x2.update(cx, |s, cx| {
                if (s.splits.ratio_x - r).abs() > 1e-4 {
                    s.splits.ratio_x = r;
                    s.mark_session_dirty(cx);
                    s.refresh(cx);
                }
            });
        };
        let shell_y = cx.entity();
        let on_y = move |ratios: Vec<f32>, _: &mut Window, cx: &mut App| {
            let Some(&r) = ratios.first() else { return };
            let r = clamp_ratio(r);
            shell_y.update(cx, |s, cx| {
                if (s.splits.ratio_y - r).abs() > 1e-4 {
                    s.splits.ratio_y = r;
                    s.mark_session_dirty(cx);
                    s.refresh(cx);
                }
            });
        };
        let shell_y2 = cx.entity();
        let on_y2 = move |ratios: Vec<f32>, _: &mut Window, cx: &mut App| {
            let Some(&r) = ratios.first() else { return };
            let r = clamp_ratio(r);
            shell_y2.update(cx, |s, cx| {
                if (s.splits.ratio_y - r).abs() > 1e-4 {
                    s.splits.ratio_y = r;
                    s.mark_session_dirty(cx);
                    s.refresh(cx);
                }
            });
        };

        let body: AnyElement = match self.eff.layout.splits {
            Splits::Single => self.pane(0, infos, m, cx).into_any_element(),
            Splits::TwoVertical => Resizable::new("split-x", &theme, vec![rx, 1.0 - rx])
                .direction(SplitDirection::Horizontal)
                .pane(
                    ResizablePane::new(self.pane(0, infos, m, cx))
                        .min_ratio(min)
                        .max_ratio(max),
                )
                .pane(
                    ResizablePane::new(self.pane(1, infos, m, cx))
                        .min_ratio(min)
                        .max_ratio(max),
                )
                .on_resize(on_x)
                .into_any_element(),
            Splits::TwoHorizontal => Resizable::new("split-y", &theme, vec![ry, 1.0 - ry])
                .direction(SplitDirection::Vertical)
                .pane(
                    ResizablePane::new(self.pane(0, infos, m, cx))
                        .min_ratio(min)
                        .max_ratio(max),
                )
                .pane(
                    ResizablePane::new(self.pane(1, infos, m, cx))
                        .min_ratio(min)
                        .max_ratio(max),
                )
                .on_resize(on_y)
                .into_any_element(),
            Splits::OneAndTwoStacked => {
                let right = Resizable::new("split-y", &theme, vec![ry, 1.0 - ry])
                    .direction(SplitDirection::Vertical)
                    .pane(
                        ResizablePane::new(self.pane(1, infos, m, cx))
                            .min_ratio(min)
                            .max_ratio(max),
                    )
                    .pane(
                        ResizablePane::new(self.pane(2, infos, m, cx))
                            .min_ratio(min)
                            .max_ratio(max),
                    )
                    .on_resize(on_y)
                    .into_any_element();
                Resizable::new("split-x", &theme, vec![rx, 1.0 - rx])
                    .direction(SplitDirection::Horizontal)
                    .pane(
                        ResizablePane::new(self.pane(0, infos, m, cx))
                            .min_ratio(min)
                            .max_ratio(max),
                    )
                    .pane(ResizablePane::new(right).min_ratio(min).max_ratio(max))
                    .on_resize(on_x)
                    .into_any_element()
            }
            Splits::Grid2x2 => {
                let top = Resizable::new("split-x-top", &theme, vec![rx, 1.0 - rx])
                    .direction(SplitDirection::Horizontal)
                    .pane(
                        ResizablePane::new(self.pane(0, infos, m, cx))
                            .min_ratio(min)
                            .max_ratio(max),
                    )
                    .pane(
                        ResizablePane::new(self.pane(1, infos, m, cx))
                            .min_ratio(min)
                            .max_ratio(max),
                    )
                    .on_resize(on_x)
                    .into_any_element();
                let bottom = Resizable::new("split-x-bottom", &theme, vec![rx, 1.0 - rx])
                    .direction(SplitDirection::Horizontal)
                    .pane(
                        ResizablePane::new(self.pane(2, infos, m, cx))
                            .min_ratio(min)
                            .max_ratio(max),
                    )
                    .pane(
                        ResizablePane::new(self.pane(3, infos, m, cx))
                            .min_ratio(min)
                            .max_ratio(max),
                    )
                    .on_resize(on_x2)
                    .into_any_element();
                Resizable::new("split-y", &theme, vec![ry, 1.0 - ry])
                    .direction(SplitDirection::Vertical)
                    .pane(ResizablePane::new(top).min_ratio(min).max_ratio(max))
                    .pane(ResizablePane::new(bottom).min_ratio(min).max_ratio(max))
                    .on_resize(on_y2)
                    .into_any_element()
            }
        };
        div()
            .relative()
            .flex_1()
            .w(relative(1.0))
            .min_w_0()
            .min_h_0()
            .child(body)
            .child(tracker)
    }

    /// The legacy split variants are no longer built (the splitters are `mk_ui::Resizable`); the
    /// private `Drag` enum and its helpers live in `app_shell.rs` (the integrator's file), so keep
    /// them referenced until it prunes them.
    #[allow(dead_code)]
    fn legacy_split_drag_variants() {
        let _ = [
            Drag::Sidebar {
                side: SidebarSide::Left,
                start_x: 0.0,
                start_w: 0,
            },
            Drag::Right {
                start_x: 0.0,
                start_w: 0.0,
            },
            Drag::DockRight {
                start_x: 0.0,
                start_w: 0.0,
            },
            Drag::DockBottom {
                start_y: 0.0,
                start_h: 0.0,
            },
            Drag::SplitX,
            Drag::SplitY,
        ];
        let _ = AppShell::start_drag;
        let _: Option<MouseDownEvent> = None;
        let _ = dragged_width(SidebarSide::Left, 0, 0.0);
        let _ = dragged_right_width(0.0, 0.0);
    }

    /// The header bar shared by the right card and the Sidebar / Main / Bottom hosts: title and
    /// icon (when known), a spacer, and the window controls on the right when this zone is the
    /// outermost one. Callers append their own buttons after it.
    fn panel_header(
        &self,
        title: Option<(SharedString, Icon)>,
        window: &Window,
        with_controls: bool,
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
        if with_controls {
            header = header.child(window_controls(&self.theme, window.is_maximized()));
        }
        header
    }

    /// The right panel: header (title, window controls) and the provider's view. `overlay`: it is
    /// the S overlay / XS drawer (no resize handle, near-opaque glass).
    fn right_card(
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
        let header = self.panel_header(registry_info, window, with_controls);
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
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let shell = cx.entity();

        let header = self.panel_header(
            Some((title, active_info.map_or(Icon::Layers, |(_, i)| i))),
            window,
            with_controls,
        );

        let close_shell = shell.clone();
        let close_id = active.clone();
        let close = IconButton::new(
            format!("panel-close-{}", zone_key(zone)),
            &theme,
            Icon::Close,
        )
        .size(24.0)
        .icon_size(12.0)
        .tooltip("Cerrar el panel")
        .on_click(move |_, _, cx| {
            close_shell.update(cx, |s, cx| s.close_panel_in(zone, &close_id, cx));
        });

        let move_shell = shell.clone();
        let move_id = active.clone();
        let move_btn = IconButton::new(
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
        });
        let header = header.child(close).child(move_btn);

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

        if ids.len() > 1 {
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
            let change_ids = ids;
            let tab_shell = shell;
            col = col.child(
                div()
                    .id(ElementId::Name(
                        format!("host-tabs-{}", zone_key(zone)).into(),
                    ))
                    .debug_selector(|| format!("host-tabs-{}", zone_key(zone)))
                    .px(px(6.0))
                    .pb(px(4.0))
                    .flex_none()
                    .overflow_hidden()
                    .child(
                        ui_kit::Tabs::new(format!("host-tabs-{}", zone_key(zone)), &theme, items)
                            .compact(true)
                            .selected(active_ix)
                            .on_change(move |ix, window, cx| {
                                if let Some(id) = change_ids.get(ix) {
                                    let id = id.clone();
                                    tab_shell.update(cx, |s, cx| {
                                        s.activate_hosted_panel(zone, &id, window, cx)
                                    });
                                }
                            }),
                    ),
            );
        }

        let body: AnyElement = match view {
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
        };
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

    /// The centre column with the Main host as a tab of the area: a strip with «Terminal» plus a
    /// tab per main-zone panel; picking a panel replaces the panes, «Terminal» brings them back.
    fn main_area(&self, panes: AnyElement, window: &Window, cx: &mut Context<Self>) -> AnyElement {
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

        let mut items: Vec<ui_kit::TabItem> = Vec::with_capacity(ids.len() + 1);
        items.push(ui_kit::TabItem::new("Terminal").icon(Icon::Terminal));
        for id in &ids {
            let (title, ic) = info_of(id)
                .map(|(t, i)| (t, Some(i)))
                .unwrap_or_else(|| (SharedString::from(id.as_str().to_owned()), None));
            let mut item = ui_kit::TabItem::new(title);
            if let Some(i) = ic {
                item = item.icon(i);
            }
            items.push(item);
        }
        let selected = if show_terminal {
            0
        } else {
            active
                .as_ref()
                .and_then(|a| ids.iter().position(|i| i == a))
                .map(|ix| ix + 1)
                .unwrap_or(0)
        };
        let tab_ids = ids;
        let tab_shell = shell;
        let strip = div()
            .id("main-zone-strip")
            .debug_selector(|| "main-zone-strip".to_string())
            .flex_none()
            .px(px(6.0))
            .pb(px(4.0))
            .bg(c.surface_0)
            .rounded(px(Radius::MD))
            .mb(px(4.0))
            .overflow_hidden()
            .child(
                ui_kit::Tabs::new("main-zone-tabs", &theme, items)
                    .compact(true)
                    .selected(selected)
                    .on_change(move |ix, window, cx| {
                        let id = if ix == 0 {
                            None
                        } else {
                            tab_ids.get(ix - 1).cloned()
                        };
                        tab_shell.update(cx, |s, cx| match id {
                            Some(id) => s.activate_hosted_panel(PanelZone::Main, &id, window, cx),
                            None => {
                                s.panel_hosts.set_show_terminal(PanelZone::Main, true);
                                s.refresh(cx);
                            }
                        });
                    }),
            );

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
    fn with_bottom_host(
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
    fn with_sidebar_host(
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
    fn panel_move_menu(&self, _window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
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
    fn confirm_overlay(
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

    fn shell_root(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let z = self.zones();
        let l = z.l.clone();
        let m = Metrics::of(l.density);
        let infos = self.infos(cx);
        let from = z.from.clone();
        let shell = cx.entity();

        // ---- rail (its buttons come from the panel registry) ----
        let rail_shell = shell.clone();
        let rail_content = div().relative().h_full().child(rail(
            &theme,
            self.rail_items(cx),
            move |action, anchor, window, cx| {
                rail_shell.update(cx, |s, cx| {
                    // A click on the rail opens an anchored menu to the right of its button.
                    s.run_rail_action_at(action, anchor, ui_kit::Side::Right, window, cx)
                });
            },
        ));
        let rail_el = self.zone(
            "zone-rail",
            true,
            Self::rail_w(&from),
            Self::rail_w(&l),
            rail_content,
        );

        // ---- sidebars (left / right) and the right panel: one `mk_ui::Resizable` split over
        // the whole body (rail excluded). Widths are persisted in px; the split works in ratios,
        // so each frame converts px <-> ratio against the measured body width.
        let collapsed = l.sidebar.width_px == COLLAPSED_SIDEBAR_W;
        let left_visible = z.left_w > 0.0;
        let rsb_visible = z.rsb_w > 0.0;
        let right_visible = z.right_w > 0.0;

        // ---- center: title row + panes
        let title_row_el = (!l.zen).then(|| cached_titlebar(&self.chrome.titlebar));
        let panes = self.pane_area(&infos, m, cx);
        let docked = self.with_dock(panes, window, cx);
        let main_content = self.main_area(docked, window, cx);
        let center_content = self.with_bottom_host(main_content, window, cx);
        // Zen: while the top bar is revealed the terminal is pushed down by its height, so the bar
        // never covers the first line (the push is instant and only lasts while it is shown).
        let zen_push = if l.zen
            && (self.drawer.reveal.top
                || self.layout_panel.is_some()
                || self.chrome.titlebar.read(cx).menu_open())
        {
            TITLEBAR_H
        } else {
            0.0
        };
        let center = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(c.bg)
            .children(title_row_el)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .mb(px(m.margin))
                    .ml(px(if left_visible { 0.0 } else { m.margin }))
                    .mr(px(if right_visible || rsb_visible {
                        0.0
                    } else {
                        m.margin
                    }))
                    .mt(px(if l.zen { m.margin + zen_push } else { 0.0 }))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .flex()
                            .child(center_content),
                    ),
            );
        let center_el: AnyElement = self.with_sidebar_host(center.into_any_element(), window, cx);

        // ---- body: rail, then the split over the docked zones
        let sidebar_left = l.sidebar.side != SidebarSide::Right;
        let body_w = (self.host.width - Self::rail_w(&l)).max(1.0);
        let translucent = self.host.blurred;
        let m_margin = m.margin;
        let sb_min = f32::from(store::config::SIDEBAR_MIN_WIDTH);
        let sb_max = f32::from(store::config::SIDEBAR_MAX_WIDTH);
        // Role: 0 = sidebar, 1 = centre, 2 = right panel, 3 = right sidebar.
        let mut entries: Vec<(u8, AnyElement, f32, f32, f32)> = Vec::new();
        if left_visible && sidebar_left {
            let w = z.left_w;
            let (mn, mx) = if collapsed {
                (w, w)
            } else {
                (sb_min + m_margin, sb_max + m_margin)
            };
            entries.push((
                0,
                div()
                    .h_full()
                    .when(!translucent, |d| d.bg(c.bg))
                    .child(cached(&self.chrome.left))
                    .into_any_element(),
                w,
                mn,
                mx,
            ));
        }
        entries.push((1, center_el, 0.0, 120.0, f32::INFINITY));
        if right_visible {
            let w = (z.right_w - GUTTER).max(1.0);
            entries.push((
                2,
                div()
                    .h_full()
                    .when(!translucent, |d| d.bg(c.bg))
                    .child(self.right_card(window, z.controls_in_right, m, false, cx))
                    .into_any_element(),
                w,
                RIGHT_MIN_W + m_margin,
                RIGHT_MAX_W + m_margin,
            ));
        }
        if rsb_visible {
            let w = z.rsb_w;
            let (mn, mx) = if collapsed {
                (w, w)
            } else {
                (sb_min + m_margin, sb_max + m_margin)
            };
            entries.push((
                3,
                div()
                    .h_full()
                    .when(!translucent, |d| d.bg(c.bg))
                    .child(cached(&self.chrome.right))
                    .into_any_element(),
                w,
                mn,
                mx,
            ));
        }
        let handles_px = GUTTER * entries.len().saturating_sub(1) as f32;
        let available = (body_w - handles_px).max(1.0);
        let fixed: f32 = entries
            .iter()
            .filter(|(role, ..)| *role != 1)
            .map(|(_, _, w, ..)| *w)
            .sum();
        let center_w = (available - fixed).max(120.0);
        let roles: Vec<u8> = entries.iter().map(|(role, ..)| *role).collect();
        let mut ratios: Vec<f32> = Vec::with_capacity(entries.len());
        let mut built: Vec<ResizablePane> = Vec::with_capacity(entries.len());
        for (role, content, width, mn, mx) in entries {
            let w = if role == 1 { center_w } else { width };
            ratios.push((w / available).max(0.001));
            built.push(
                ResizablePane::new(content)
                    .min_ratio((mn / available).clamp(0.0, 1.0))
                    .max_ratio((mx / available).clamp(0.0, 1.0)),
            );
        }
        let resize_shell = shell.clone();
        let on_body_resize = move |next: Vec<f32>, _: &mut Window, cx: &mut App| {
            resize_shell.update(cx, |s, cx| {
                s.apply_body_split(&next, &roles, sidebar_left, cx)
            });
        };
        let body_split = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .child(
                ui_kit::Resizable::new("shell-body-split", &self.theme, ratios)
                    .direction(ui_kit::SplitDirection::Horizontal)
                    .panes(built)
                    .on_resize(on_body_resize),
            )
            .into_any_element();

        // ---- bottom bar (its mode follows the layout: see `sync_chrome`)
        let status_el =
            (bar_height(l.bottom_bar) > 0.0 || bar_height(from.bottom_bar) > 0.0).then(|| {
                self.zone(
                    "zone-status",
                    false,
                    bar_height(from.bottom_bar),
                    bar_height(l.bottom_bar),
                    self.status.clone(),
                )
            });

        // ---- zen reveal overlays, drawers
        let zen_overlays = l.zen.then(|| self.zen_overlays(cx));
        let drawers = self.drawers(window, m, cx);

        let mut body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_row();
        body = body.child(div().h_full().bg(c.bg).child(rail_el));
        body = body.child(body_split);
        body = body.children(drawers);
        let panels_picker = cx.try_global::<PanelsUi>().map(|ui| ui.panel.clone());
        let move_menu = self.panel_move_menu(window, cx);

        let mut key_context = String::from("AppShell");
        if self.prompts.confirm_close.is_some()
            || self.prompts.confirm_many.is_some()
            || self.prompts.restore.is_some()
            || self.prompts.apply.is_some()
        {
            key_context.push_str(" CloseConfirm");
        }
        if self.drawer.open.is_some() {
            key_context.push_str(" Drawer");
        }
        let confirm = self
            .prompts
            .confirm_close
            .as_ref()
            .map(|(_, why)| why.clone());
        let hint_el = self.prompts.hint.clone().map(|h| {
            let (a, b) = (shell.clone(), shell.clone());
            hint_card(
                &theme,
                &h,
                bar_height(l.bottom_bar) + m.margin + 8.0,
                move |action, window, cx| {
                    a.update(cx, |s, cx| s.run_hint_action(action, window, cx))
                },
                move |_, cx| b.update(cx, |s, cx| s.dismiss_hint(cx)),
            )
        });
        let overlay_bottom = bar_height(l.bottom_bar) + m.margin + 8.0;
        let update_el = self.update_card(
            // above the hint when both show
            overlay_bottom
                + if self.prompts.hint.is_some() {
                    52.0
                } else {
                    0.0
                },
            cx,
        );
        let approvals_el = self.approval_overlay(overlay_bottom, cx);
        let whats_new_el = self.whats_new_overlay(cx);
        let frame_stats = cx
            .try_global::<Services>()
            .and_then(|s| s.doctor())
            .map(|d| d.read(cx).frame_stats());
        div()
            .id("app-shell")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .when(!translucent, |d| d.bg(c.bg))
            .text_color(c.text)
            .font_family(ty.ui_family)
            .key_context(key_context.as_str())
            .on_action(cx.listener(Self::toggle_theme))
            .on_action(
                cx.listener(|this, _: &NewTab, window, cx| this.open_new_tab_menu(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &NewTerminalTab, window, cx| this.new_tab_here(window, cx)),
            )
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if let Some(id) = this.active_id() {
                    this.request_close(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.mru_step(1, window, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| this.mru_step(-1, window, cx)))
            .on_action(
                cx.listener(|this, _: &NextTabInOrder, window, cx| this.cycle_tab(1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PrevTabInOrder, window, cx| this.cycle_tab(-1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &PinTab, _, cx| this.pin_active(cx)))
            .on_action(cx.listener(|this, _: &CloseOtherTabs, window, cx| {
                this.close_scope_of_active(crate::tab_state::CloseScope::Others, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseTabsToRight, window, cx| {
                this.close_scope_of_active(crate::tab_state::CloseScope::Right, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseProjectTabs, window, cx| {
                this.close_scope_of_active(crate::tab_state::CloseScope::Project, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowAllTabs, window, cx| this.show_all_tabs(window, cx)),
            )
            .on_modifiers_changed(cx.listener(|this, e: &gpui::ModifiersChangedEvent, _, _| {
                // Ctrl came up: the Ctrl+Tab walk is over.
                if !e.modifiers.control {
                    this.end_mru_walk();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleLayoutPanel, window, cx| {
                this.toggle_layout_panel(window, cx)
            }))
            .on_action(cx.listener(|this, _: &TogglePanelsPanel, window, cx| {
                this.toggle_panels_picker(window, cx)
            }))
            .on_action(cx.listener(|_, _: &ToggleFullscreen, window, _| window.toggle_fullscreen()))
            .on_action(cx.listener(|this, _: &NextAttention, _, cx| this.next_attention(cx)))
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar_collapsed(cx)),
            )
            .on_action(cx.listener(|this, _: &FocusSidebar, window, cx| {
                this.focus_zone(Zone::Sidebar, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusTerminal, window, cx| {
                this.focus_zone(Zone::Main, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NextZone, window, cx| this.cycle_zone(1, window, cx)))
            .on_action(
                cx.listener(|this, _: &PrevZone, window, cx| this.cycle_zone(-1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ui_palette::TogglePalette, window, cx| {
                    this.toggle_palette(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ToggleHistory, window, cx| {
                this.toggle_history_browser(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CancelOverlay, _, cx| this.close_overlay(cx)))
            .on_action(cx.listener(|this, _: &ConfirmClose, window, cx| {
                if let Some((id, _)) = this.prompts.confirm_close.clone() {
                    this.close_tab(id, window, cx);
                } else if this.prompts.confirm_many.is_some() {
                    this.confirm_many_accept(window, cx);
                } else if this.prompts.restore.is_some() {
                    this.confirm_restore(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CancelClose, _, cx| {
                this.prompts.confirm_close = None;
                this.prompts.confirm_many = None;
                this.prompts.restore = None;
                this.prompts.apply = None;
                this.refresh(cx);
            }))
            .on_action(cx.listener(|this, _: &Jump1, w, cx| this.jump_tab(0, w, cx)))
            .on_action(cx.listener(|this, _: &Jump2, w, cx| this.jump_tab(1, w, cx)))
            .on_action(cx.listener(|this, _: &Jump3, w, cx| this.jump_tab(2, w, cx)))
            .on_action(cx.listener(|this, _: &Jump4, w, cx| this.jump_tab(3, w, cx)))
            .on_action(cx.listener(|this, _: &Jump5, w, cx| this.jump_tab(4, w, cx)))
            .on_action(cx.listener(|this, _: &Jump6, w, cx| this.jump_tab(5, w, cx)))
            .on_action(cx.listener(|this, _: &Jump7, w, cx| this.jump_tab(6, w, cx)))
            .on_action(cx.listener(|this, _: &Jump8, w, cx| this.jump_tab(7, w, cx)))
            .on_action(cx.listener(|this, _: &Jump9, w, cx| this.jump_tab(8, w, cx)))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| this.on_mouse_move(e, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_drag(cx)),
            )
            .child(ui_doctor::frame_begin())
            .child(body)
            .children(status_el.map(|s| div().w_full().bg(c.bg).child(s)))
            .children(zen_overlays)
            .children(hint_el)
            .children(update_el)
            .children(approvals_el)
            .children(confirm.map(|why| self.confirm_overlay(&why, cx)))
            .children(
                self.prompts
                    .confirm_many
                    .as_ref()
                    .map(|c| self.confirm_many_overlay(c, cx)),
            )
            .children(
                self.prompts
                    .restore
                    .as_ref()
                    .map(|r| self.restore_overlay(r, cx)),
            )
            .children(
                self.prompts
                    .apply
                    .as_ref()
                    .map(|p| self.apply_overlay(p, cx)),
            )
            .children(
                self.prompts
                    .new_tab_menu
                    .then(|| self.new_tab_menu_el(window, cx)),
            )
            .children(self.project_overlays(window, cx))
            .children(whats_new_el)
            .children(
                self.sched
                    .dialog
                    .as_ref()
                    .map(|d| self.schedule_overlay(d, cx)),
            )
            .children(self.sched.list.then(|| self.schedule_list_overlay(cx)))
            // The palette and the history search are the last children: absolute full-window
            // overlays (nothing while closed).
            .child(self.history_browser.clone())
            .child(self.palette.clone())
            .children(panels_picker)
            .children(move_menu)
            // Opt-in performance HUD (bottom-right): nothing at all while disabled.
            .children(
                frame_stats
                    .as_ref()
                    .and_then(|s| ui_doctor::perf::hud(&theme, s, self.config.debug.perf_hud)),
            )
            .children(frame_stats.map(ui_doctor::frame_end))
            .into_any_element()
    }

    /// The sidebar / right panel as drawers (XS) or overlays (S) over the main area: a subtle scrim
    /// below the titlebar (so the window controls stay reachable) and the panel sliding in from its
    /// edge. Click on the scrim or Esc closes it.
    fn drawers(&self, window: &Window, m: Metrics, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(which) = self.drawer.open else {
            return Vec::new();
        };
        let epoch = self.drawer.epoch as usize;
        let w = drawer_width(self.host.width);
        let shell = cx.entity();
        let scrim = div()
            .id("drawer-scrim")
            .absolute()
            .top(px(TITLEBAR_H))
            .left_0()
            .right_0()
            .bottom_0()
            .occlude()
            .bg(Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.0,
                a: 0.28,
            })
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                shell.update(cx, |s, cx| s.close_overlay(cx))
            })
            .into_any_element();
        let animation = || Animation::new(BASE).with_easing(|t| SHEET.solve(t).clamp(0.0, 1.0));
        let panel = match which {
            Overlay::Left => {
                let x = if self.eff.layout.rail == RailVisibility::Visible {
                    RAIL_WIDTH
                } else {
                    0.0
                };
                let total = w + m.margin;
                div()
                    .id("drawer-left")
                    .bg(self.theme.colors.bg)
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(x))
                    .w(px(total))
                    .occlude()
                    .child(cached(&self.chrome.drawer))
                    .with_animation(
                        ElementId::from(("drawer-in-left", epoch)),
                        animation(),
                        move |el, t| el.left(px(x - total * (1.0 - t))),
                    )
                    .into_any_element()
            }
            Overlay::Right => {
                let total = w + GUTTER + m.margin;
                div()
                    .id("drawer-right")
                    .bg(self.theme.colors.bg)
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(px(total))
                    .occlude()
                    .child(self.right_card(window, true, m, true, cx))
                    .with_animation(
                        ElementId::from(("drawer-in-right", epoch)),
                        animation(),
                        move |el, t| el.right(px(-total * (1.0 - t))),
                    )
                    .into_any_element()
            }
        };
        vec![scrim, panel]
    }

    /// Zen mode: invisible hover strips at the top and left edges reveal the tab bar (with the
    /// window controls) and a floating sidebar. They hide again when the pointer leaves them, and
    /// stay while the layout popover is open. The top bar pushes the terminal down while shown
    /// (see `shell_root`), the floating sidebar is glass over it.
    fn zen_overlays(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shell = cx.entity();
        let reveal = self.drawer.reveal;
        let keep = self.layout_panel.is_some() || self.chrome.titlebar.read(cx).menus_open();
        let strip = |edge: &'static str, top: bool| {
            let shell = shell.clone();
            let d = div().id(edge).absolute();
            let d = if top {
                d.top_0().left_0().right_0().h(px(EDGE_STRIP))
            } else {
                d.top(px(TITLEBAR_H)).left_0().bottom_0().w(px(EDGE_STRIP))
            };
            d.on_hover(move |hovered, _, cx| {
                if *hovered {
                    shell.update(cx, |s, cx| {
                        if top {
                            s.drawer.reveal.top = true;
                        } else {
                            s.drawer.reveal.left = true;
                        }
                        s.refresh(cx);
                    });
                }
            })
        };
        let hide = |top: bool| {
            let shell = shell.clone();
            move |hovered: &bool, _: &mut Window, cx: &mut App| {
                if !*hovered {
                    shell.update(cx, |s, cx| {
                        let keep =
                            s.layout_panel.is_some() || s.chrome.titlebar.read(cx).menus_open();
                        if top && !keep {
                            s.drawer.reveal.top = false;
                        } else if !top {
                            s.drawer.reveal.left = false;
                        }
                        s.refresh(cx);
                    });
                }
            }
        };

        let top_bar = if reveal.top || keep {
            div()
                .id("zen-top")
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .occlude()
                .on_hover(hide(true))
                .child(cached_titlebar(&self.chrome.titlebar))
                .into_any_element()
        } else {
            strip("zen-top-strip", true).into_any_element()
        };

        let left_panel = if reveal.left {
            div()
                .id("zen-left")
                .absolute()
                .top(px(TITLEBAR_H))
                .left_0()
                .bottom_0()
                .w(px(ZEN_SIDEBAR_W + 8.0))
                .occlude()
                .on_hover(hide(false))
                .py(px(8.0))
                .pl(px(8.0))
                .child(cached(&self.chrome.zen))
                .into_any_element()
        } else {
            strip("zen-left-strip", false).into_any_element()
        };

        div()
            .absolute()
            .size_full()
            .child(left_panel)
            .child(top_bar)
    }
}
