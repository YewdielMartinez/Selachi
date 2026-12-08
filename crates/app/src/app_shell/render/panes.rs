//! Zones, panes, pane headers and the split area. Moved out of `render.rs`.

use super::*;
use ui_kit::Button;

impl AppShell {
    /// Wraps `content` in a zone of animated size. With no transition (or equal sizes) it is a
    /// plain fixed-size box; otherwise the box animates `from -> to` while the content keeps its
    /// final size and is clipped, so nothing reflows during the 200 ms.
    pub(super) fn zone(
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
    pub(super) fn pane_area(
        &self,
        infos: &[TabInfo],
        m: Metrics,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (rx, ry) = (
            clamp_ratio(self.splits.ratio_x),
            clamp_ratio(self.splits.ratio_y),
        );
        let bounds = self.splits.bounds.clone();
        let tracker = canvas(move |b, _, _| bounds.set(b), |_, (), _, _| {})
            .absolute()
            .size_full();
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
            Splits::TwoVertical => self.split_two_vertical(infos, m, rx, on_x, cx),
            Splits::TwoHorizontal => self.split_two_horizontal(infos, m, ry, on_y, cx),
            Splits::OneAndTwoStacked => {
                self.split_one_and_two(infos, m, rx, ry, on_x, on_y, cx)
            }
            Splits::Grid2x2 => self.split_grid(infos, m, rx, ry, on_x, on_x2, on_y2, cx),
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


    /// Two panes side by side (`Splits::TwoVertical`).
    fn split_two_vertical(
        &self,
        infos: &[TabInfo],
        m: Metrics,
        rx: f32,
        on: impl Fn(Vec<f32>, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use ui_kit::{Resizable, ResizablePane, SplitDirection};
        let theme = self.theme;
        let min = crate::splits::MIN_RATIO;
        let max = 1.0 - min;
        Resizable::new("split-x", &theme, vec![rx, 1.0 - rx])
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
            .on_resize(on)
            .into_any_element()
    }

    /// Two panes stacked (`Splits::TwoHorizontal`).
    fn split_two_horizontal(
        &self,
        infos: &[TabInfo],
        m: Metrics,
        ry: f32,
        on: impl Fn(Vec<f32>, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use ui_kit::{Resizable, ResizablePane, SplitDirection};
        let theme = self.theme;
        let min = crate::splits::MIN_RATIO;
        let max = 1.0 - min;
        Resizable::new("split-y", &theme, vec![ry, 1.0 - ry])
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
            .on_resize(on)
            .into_any_element()
    }

    /// One pane on the left and two stacked on the right (`Splits::OneAndTwoStacked`).
    #[allow(clippy::too_many_arguments)]
    fn split_one_and_two(
        &self,
        infos: &[TabInfo],
        m: Metrics,
        rx: f32,
        ry: f32,
        on_x: impl Fn(Vec<f32>, &mut Window, &mut App) + 'static,
        on_y: impl Fn(Vec<f32>, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use ui_kit::{Resizable, ResizablePane, SplitDirection};
        let theme = self.theme;
        let min = crate::splits::MIN_RATIO;
        let max = 1.0 - min;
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

    /// The 2x2 grid (`Splits::Grid2x2`).
    #[allow(clippy::too_many_arguments)]
    fn split_grid(
        &self,
        infos: &[TabInfo],
        m: Metrics,
        rx: f32,
        ry: f32,
        on_x: impl Fn(Vec<f32>, &mut Window, &mut App) + 'static,
        on_x2: impl Fn(Vec<f32>, &mut Window, &mut App) + 'static,
        on_y2: impl Fn(Vec<f32>, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use ui_kit::{Resizable, ResizablePane, SplitDirection};
        let theme = self.theme;
        let min = crate::splits::MIN_RATIO;
        let max = 1.0 - min;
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
}
