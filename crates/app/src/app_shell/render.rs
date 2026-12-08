//! Painting the shell. Everything here only *reads* the shell: no state changes, no tasks, no
//! database (those live in the event handlers; see the module docs of `app_shell`).
//!
//! The long halves live in child modules: [`shell`] (the onboarding root and `shell_root`),
//! [`panes`] (zones, panes, split area) and [`cards`] (right card, panel hosts, move menu).

use super::*;

mod cards;
mod panes;
mod shell;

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
