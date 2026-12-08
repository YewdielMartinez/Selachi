use gpui::{
    AnyElement, App, Context, Div, IntoElement, SharedString, Transformation, Window, div,
    px, radians, transparent_black,
};
use store::{
    BottomBar, Density, GroupBy, PanelId, RailVisibility, ResolvedLayout, SidebarSide, Splits,
    TabsPosition,
};
use theme::Radius;
use ui_kit::{Icon, Pill, Tooltip, icon};

use crate::state::{ALL_SECTIONS, section_label};
use crate::wire;
use crate::{STEP_CONTEXT, StepNext, StepPrev};

use super::*;

impl LayoutPanel {
    fn sections_row(&mut self, layout: &ResolvedLayout, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let this = cx.entity();
        let enabled = layout.sidebar.sections.clone();
        let order = enabled.iter().map(|s| (*s, true)).chain(
            ALL_SECTIONS
                .iter()
                .filter(|s| !enabled.contains(s))
                .map(|s| (*s, false)),
        );
        let last_on = enabled.len().saturating_sub(1);

        // A 24 px arrow button; `up` rotates the chevron half a turn.
        let arrow = |id: SharedString, up: bool| {
            div()
                .id(id)
                .occlude()
                .tab_index(0)
                .focus(move |s| s.border_color(c.accent))
                .size(px(22.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .border_2()
                .border_color(transparent_black())
                .rounded(px(Radius::CHIP))
                .cursor_pointer()
                .hover(move |s| s.bg(c.surface_4))
                .child(icon(Icon::ChevronDown, 14.0, c.muted).with_transformation(
                    Transformation::rotate(radians(if up { std::f32::consts::PI } else { 0.0 })),
                ))
        };

        let rows = order.enumerate().map(|(ix, (section, on))| {
            let toggle = {
                let this = this.clone();
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                    this.update(cx, |p, cx| {
                        p.edit(window, cx, |l| {
                            if l.sidebar.sections.contains(&section) {
                                l.sidebar.sections.retain(|s| *s != section);
                            } else {
                                l.sidebar.sections.push(section);
                            }
                        })
                    });
                }
            };
            let mv = |dir: isize| {
                let this = this.clone();
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                    this.update(cx, |p, cx| {
                        p.edit(window, cx, |l| {
                            let s = &mut l.sidebar.sections;
                            if let Some(i) = s.iter().position(|x| *x == section) {
                                let j = i.saturating_add_signed(dir).min(s.len().saturating_sub(1));
                                s.swap(i, j);
                            }
                        })
                    });
                }
            };
            let name = section_label(section);
            let mut row = div()
                .id(SharedString::from(format!("section-{name}")))
                .tab_index(0)
                .focus(move |s| s.bg(c.surface_4))
                .w(px(200.0))
                .h(px(28.0))
                .flex_none()
                .pl(px(10.0))
                .pr(px(3.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .rounded(px(Radius::PILL))
                .cursor_pointer()
                .text_size(px(t.typography.ui_size_md))
                .on_click(toggle);
            row = if on {
                row.bg(c.surface_3).text_color(c.text)
            } else {
                row.text_color(c.muted)
                    .hover(move |s| s.bg(c.surface_2).text_color(c.text))
            };
            row = row
                .child(
                    div()
                        .w(px(14.0))
                        .flex_none()
                        .when(on, |d| d.child(icon(Icon::Check, 14.0, c.text))),
                )
                .child(div().flex_1().child(section_label(section)));
            if on {
                let up = arrow(SharedString::from(format!("section-up-{name}")), true);
                let down = arrow(SharedString::from(format!("section-down-{name}")), false);
                let up = if ix > 0 {
                    up.on_click(mv(-1)).into_any_element()
                } else {
                    div().size(px(22.0)).into_any_element()
                };
                let down = if ix < last_on {
                    down.on_click(mv(1)).into_any_element()
                } else {
                    div().size(px(22.0)).into_any_element()
                };
                row = row.child(up).child(down);
            }
            row.into_any_element()
        });
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .py(px(4.0))
            .children(rows)
            .into_any_element()
    }

    fn splits_row(
        &mut self,
        current: Splits,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const ALL: [(Splits, &str); 5] = [
            (Splits::Single, "Un panel"),
            (Splits::TwoVertical, "2 en columnas"),
            (Splits::TwoHorizontal, "2 en filas"),
            (Splits::OneAndTwoStacked, "1 + 2 apiladas"),
            (Splits::Grid2x2, "Cuadrícula 2×2"),
        ];
        let t = self.theme;
        let c = t.colors;
        let this = cx.entity();
        let cur_ix = ALL.iter().position(|(s, _)| *s == current);
        let step = move |p: &mut Self, dir: isize, window: &mut Window, cx: &mut Context<Self>| {
            let ix = stepped(cur_ix, ALL.len(), dir);
            if Some(ix) != cur_ix {
                let v = ALL[ix].0;
                p.edit(window, cx, |l| l.splits = v);
            }
        };
        self.ring(
            div().id("splits-focus"),
            &self.splits_focus,
            window,
            Radius::SM + 2.0,
        )
        .track_focus(&self.splits_focus)
        .key_context(STEP_CONTEXT)
        .on_action(cx.listener(move |p, _: &StepPrev, window, cx| step(p, -1, window, cx)))
        .on_action(cx.listener(move |p, _: &StepNext, window, cx| step(p, 1, window, cx)))
        .flex()
        .flex_row()
        .gap(px(4.0))
        .children(ALL.iter().map(|(s, name)| {
            let this = this.clone();
            let s = *s;
            let sel = s == current;
            div()
                .id(SharedString::from(format!("split-{name}")))
                .p(px(2.0))
                .rounded(px(Radius::SM))
                .border_2()
                .border_color(if sel {
                    c.accent.into()
                } else {
                    transparent_black()
                })
                .cursor_pointer()
                .tooltip(Tooltip::text(&t, *name))
                .child(wire::split_icon(&t, s, sel))
                .on_click(move |_, window, cx| {
                    this.update(cx, |p, cx| p.edit(window, cx, |l| l.splits = s));
                })
        }))
        .into_any_element()
    }

    pub(super) fn fine_options(
        &mut self,
        l: &ResolvedLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Div; 5] {
        let tabs_group = self.tabs_group(l, cx);
        let sidebar_group = self.sidebar_group(l, cx);
        let titlebar_group = self.titlebar_group(l, cx);
        let zones_group = self.zones_group(l, window, cx);
        let look_group = self.look_group(l, cx);
        [
            tabs_group,
            sidebar_group,
            titlebar_group,
            zones_group,
            look_group,
        ]
    }

    fn tabs_group(&mut self, l: &ResolvedLayout, cx: &mut Context<Self>) -> Div {
        // Pestañas.
        let tabs = self.seg(
            "tabs",
            &[
                (TabsPosition::Top, "Arriba"),
                (TabsPosition::Sidebar, "Sidebar"),
                (TabsPosition::Hidden, "Ocultas"),
            ],
            Some(l.tabs_position),
            |l, v| l.tabs_position = v,
            cx,
        );
        let also_top = self.toggle(
            "tabs-also-top",
            l.tabs_also_top,
            |l, v| l.tabs_also_top = v,
            cx,
        );
        self.group(
            "Pestañas",
            vec![
                self.row("Posición", tabs).into_any_element(),
                self.row("Pestañas arriba también (con la sidebar)", also_top)
                    .into_any_element(),
            ],
        )
    }

    fn sidebar_group(&mut self, l: &ResolvedLayout, cx: &mut Context<Self>) -> Div {
        let base = self.state.base_layout();
        // Sidebar.
        let side = self.seg(
            "sidebar-side",
            &[
                (SidebarSide::Left, "Izquierda"),
                (SidebarSide::Right, "Derecha"),
                (SidebarSide::Hidden, "Oculta"),
            ],
            Some(l.sidebar.side),
            |l, v| l.sidebar.side = v,
            cx,
        );
        let width = self.slider(
            "sidebar-width",
            (180.0, 480.0, 10.0),
            f32::from(l.sidebar.width_px),
            f32::from(base.sidebar.width_px),
            "px",
            |l, v| l.sidebar.width_px = v as u16,
            cx,
        );
        let sections = self.sections_row(l, cx);
        let group_by = self.seg(
            "group-by",
            &[
                (GroupBy::Project, "Proyecto"),
                (GroupBy::Status, "Estado"),
                (GroupBy::Agent, "Agente"),
                (GroupBy::None, "Ninguno"),
            ],
            Some(l.sidebar.group_by),
            |l, v| l.sidebar.group_by = v,
            cx,
        );
        let show_actions = self.toggle(
            "sb-actions",
            l.sidebar.show_actions,
            |l, v| l.sidebar.show_actions = v,
            cx,
        );
        let panel_icons = self.toggle(
            "sb-icons",
            l.sidebar.panel_icons,
            |l, v| l.sidebar.panel_icons = v,
            cx,
        );
        let nested = self.toggle(
            "sb-nested",
            l.sidebar.nested_tabs,
            |l, v| l.sidebar.nested_tabs = v,
            cx,
        );
        let footer = self.toggle(
            "sb-footer",
            l.sidebar.footer_usage,
            |l, v| l.sidebar.footer_usage = v,
            cx,
        );
        let row_model = self.toggle(
            "sb-model",
            l.sidebar.row_model,
            |l, v| l.sidebar.row_model = v,
            cx,
        );
        let row_time = self.toggle(
            "sb-time",
            l.sidebar.row_time,
            |l, v| l.sidebar.row_time = v,
            cx,
        );
        self.group(
            "Sidebar",
            vec![
                self.row("Posición", side).into_any_element(),
                self.row("Ancho", width).into_any_element(),
                self.row("Secciones", sections)
                    .items_start()
                    .into_any_element(),
                self.row_wide("Agrupar por", group_by).into_any_element(),
                self.row("Acciones «Nueva pestaña» y «Buscar»", show_actions)
                    .into_any_element(),
                self.row("Fila de iconos de paneles", panel_icons)
                    .into_any_element(),
                self.row("Pestañas dentro de su espacio", nested)
                    .into_any_element(),
                self.row("Uso y Ajustes al pie", footer).into_any_element(),
                self.row("Modelo y rama en cada fila", row_model)
                    .into_any_element(),
                self.row("Tiempo en cada fila", row_time).into_any_element(),
            ],
        )
    }

    fn titlebar_group(&mut self, l: &ResolvedLayout, cx: &mut Context<Self>) -> Div {
        // Botones de la barra de título.
        let chips = self.titlebar_chips(l, cx);
        self.group(
            "Barra de título",
            vec![
                self.row_wide("Botones de paneles", chips)
                    .items_start()
                    .into_any_element(),
            ],
        )
    }

    fn zones_group(
        &mut self,
        l: &ResolvedLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let right = |id: &str| Some(PanelId::new(id));
        // Zonas.
        let rail = self.toggle(
            "rail",
            l.rail == RailVisibility::Visible,
            |l, v| {
                l.rail = if v {
                    RailVisibility::Visible
                } else {
                    RailVisibility::Hidden
                }
            },
            cx,
        );
        let right_panel = self.seg(
            "right-panel",
            &[
                (right(store::config::panel_ids::GIT), "Git"),
                (right(store::config::panel_ids::CONTEXT), "Contexto"),
                (right(store::config::panel_ids::PROCS), "Procesos"),
                (right(store::config::panel_ids::FILES), "Archivos"),
                (None, "Ninguno"),
            ],
            Some(l.right_panel.clone()),
            |l, v| l.right_panel = v,
            cx,
        );
        let bottom = self.seg(
            "bottom-bar",
            &[
                (BottomBar::Compact, "Compacta"),
                (BottomBar::Full, "Completa"),
                (BottomBar::Hidden, "Oculta"),
            ],
            Some(l.bottom_bar),
            |l, v| l.bottom_bar = v,
            cx,
        );
        let splits = self.splits_row(l.splits, window, cx);
        self.group(
            "Zonas",
            vec![
                self.row("Rail de iconos", rail).into_any_element(),
                self.row_wide("Panel derecho", right_panel)
                    .into_any_element(),
                self.row("Barra inferior", bottom).into_any_element(),
                self.row("Splits", splits).into_any_element(),
            ],
        )
    }

    fn look_group(&mut self, l: &ResolvedLayout, cx: &mut Context<Self>) -> Div {
        let base = self.state.base_layout();
        // Apariencia.
        let density = self.seg(
            "density",
            &[
                (Density::Compact, "Compacta"),
                (Density::Comfortable, "Cómoda"),
            ],
            Some(l.density),
            |l, v| l.density = v,
            cx,
        );
        let translucency = self.slider(
            "translucency",
            (0.0, 100.0, 5.0),
            f32::from(l.sidebar_translucency),
            f32::from(base.sidebar_translucency),
            "%",
            |l, v| l.sidebar_translucency = v as u8,
            cx,
        );
        let breadcrumb = self.toggle("breadcrumb", l.breadcrumb, |l, v| l.breadcrumb = v, cx);
        let motion = self.toggle(
            "reduced-motion",
            l.reduced_motion,
            |l, v| l.reduced_motion = v,
            cx,
        );
        let zen = self.toggle("zen", l.zen, |l, v| l.zen = v, cx);
        self.group(
            "Apariencia",
            vec![
                self.row("Densidad", density).into_any_element(),
                self.row("Translucidez", translucency).into_any_element(),
                self.row("Breadcrumb", breadcrumb).into_any_element(),
                self.row("Reducir movimiento", motion).into_any_element(),
                self.row("Modo Zen", zen).into_any_element(),
            ],
        )
    }

    /// One toggle chip per button the titlebar can show (right panels, review, layout). Each chip is
    /// a focusable `Pill`; the active ones carry a check.
    fn titlebar_chips(&mut self, l: &ResolvedLayout, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let this = cx.entity();
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.0))
            .max_w(px(300.0))
            .children(TITLEBAR_BUTTONS.iter().map(|(id, label)| {
                let on = l.titlebar.has(id);
                let this = this.clone();
                let id = *id;
                Pill::compact(format!("tb-btn-{id}"), &t)
                    .label(*label)
                    .active(on)
                    .when(on, |p| p.icon(Icon::Check))
                    .on_click(move |_, window, cx| {
                        this.update(cx, |p, cx| {
                            p.edit(window, cx, |l| {
                                let list = &mut l.titlebar.panel_buttons;
                                if on {
                                    list.retain(|b| b.as_str() != id);
                                } else {
                                    list.push(PanelId::new(id));
                                    // Keep the canonical order of the chips.
                                    let pos = |b: &PanelId| {
                                        TITLEBAR_BUTTONS
                                            .iter()
                                            .position(|(i, _)| *i == b.as_str())
                                            .unwrap_or(usize::MAX)
                                    };
                                    list.sort_by_key(pos);
                                }
                            });
                        });
                    })
            }))
    }
}
