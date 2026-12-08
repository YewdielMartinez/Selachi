use std::rc::Rc;

use gpui::{
    AnyElement, Context, Div, IntoElement, SharedString, Stateful, Window, div, px,
    transparent_black,
};
use store::{PresetId, ResolvedLayout};
use theme::Radius;
use ui_kit::{Button, Icon, Pill, SectionLabel};

use crate::state::Scope;
use crate::wire;
use crate::{STEP_CONTEXT, StepNext, StepPrev};

use super::*;

impl LayoutPanel {
    pub(super) fn header(&mut self, layout: &ResolvedLayout, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let this = cx.entity();

        let scope_control = self.state.project_name().map(|name| {
            let name: String = if name.chars().count() > 16 {
                name.chars().take(15).chain(['…']).collect()
            } else {
                name
            };
            let labels = vec![
                SharedString::from("Global"),
                SharedString::from(format!("Este proyecto ({name})")),
            ];
            let selected = Some(usize::from(self.state.scope() == Scope::Project));
            self.seg_core(
                "scope",
                labels,
                selected,
                t.colors.surface_1,
                |p, ix, _, cx| {
                    p.set_scope(
                        if ix == 1 {
                            Scope::Project
                        } else {
                            Scope::Global
                        },
                        cx,
                    )
                },
                cx,
            )
        });

        let override_row =
            (self.state.cwd().is_some() && self.state.has_project_override()).then(|| {
                let this = this.clone();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(Pill::compact("override-pill", &t).label("Override activo"))
                    .child(
                        Button::ghost("override-remove", &t, "Quitar override").on_click(
                            move |_, window, cx| {
                                this.update(cx, |p, cx| p.remove_override(window, cx));
                            },
                        ),
                    )
            });

        let reset = Button::tonal("reset", &t, "Restablecer preset")
            .disabled(!self.state.is_modified())
            .on_click(move |_, window, cx| this.update(cx, |p, cx| p.reset(window, cx)));

        let left = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(t.typography.ui_size_lg))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child("Diseño"),
                    )
                    .child(
                        div()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child("Los cambios se aplican al instante"),
                    ),
            )
            .children(scope_control.map(|ctl| div().flex().flex_row().child(ctl)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(reset)
                    .children(override_row),
            );

        let preview = div()
            .flex_none()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(6.0))
            .child(wire::wireframe(&t, layout, wire::PREVIEW).selected(true))
            .child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child("Vista previa"),
            );

        div()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(16.0))
            .child(left)
            .child(preview)
    }

    #[allow(clippy::too_many_arguments)]
    fn preset_card(
        &self,
        id: PresetId,
        name: String,
        description: &'static str,
        layout: &ResolvedLayout,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let this = cx.entity();
        let custom_name = matches!(id, PresetId::Custom(_)).then(|| name.clone());
        let key = preset_key(&id);
        let pick = id;
        let mut card = div()
            .id(SharedString::from(format!("preset-{key}")))
            .relative()
            .w(px(CARD_W))
            .flex_none()
            .p(px(3.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .rounded(px(Radius::SM))
            .bg(if selected { c.surface_3 } else { c.surface_1 })
            .border_2()
            .border_color(if selected {
                c.accent.into()
            } else {
                transparent_black()
            })
            .cursor_pointer()
            .when(!selected, |d| d.hover(move |s| s.bg(c.surface_3)))
            .child(wire::wireframe(&t, layout, wire::THUMB).selected(selected))
            .child(
                div()
                    .px(px(4.0))
                    .pb(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(t.typography.ui_size_md))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(c.text)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(SharedString::from(name)),
                    )
                    .child(
                        div()
                            .min_h(px(42.0))
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(description),
                    ),
            )
            .on_click({
                let this = this.clone();
                move |_, window, cx| {
                    let id = pick.clone();
                    this.update(cx, |p, cx| p.pick_preset(id, window, cx));
                }
            });
        if let Some(n) = custom_name {
            // The kit's icon button: the wheel and the card's hover pass through it.
            let del = div().absolute().top(px(8.0)).right(px(8.0)).child(
                ui_kit::IconButton::new(
                    SharedString::from(format!("preset-del-{key}")),
                    &t,
                    Icon::Close,
                )
                .size(20.0)
                .icon_size(12.0)
                .passthrough(true)
                .tooltip("Eliminar preset")
                .on_click(move |_, window, cx| {
                    let n = n.clone();
                    this.update(cx, |p, cx| p.delete_preset(&n, window, cx));
                }),
            );
            card = card.child(del);
        }
        card
    }

    pub(super) fn presets(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let mut entries: Vec<(PresetId, String, &'static str, ResolvedLayout)> = self
            .builtins
            .iter()
            .map(|(id, name, description, layout)| {
                (id.clone(), name.clone(), *description, layout.clone())
            })
            .collect();
        for p in &self.state.config().custom_presets {
            let mut l = p.layout.clone();
            let _ = l.normalize();
            entries.push((PresetId::parse(&p.name), p.name.clone(), "Preset propio", l));
        }
        let active = self.state.active_preset();
        let ids: Rc<Vec<PresetId>> = Rc::new(entries.iter().map(|e| e.0.clone()).collect());
        let active_ix = active
            .as_ref()
            .and_then(|a| ids.iter().position(|i| i == a));

        let cards: Vec<AnyElement> = entries
            .into_iter()
            .map(|(id, name, desc, layout)| {
                let selected = Some(&id) == active.as_ref();
                self.preset_card(id, name, desc, &layout, selected, cx)
                    .into_any_element()
            })
            .collect();

        let grid = self
            .ring(div().id("presets-focus"), &self.presets_focus, window, 16.0)
            .track_focus(&self.presets_focus)
            .key_context(STEP_CONTEXT)
            .on_action(cx.listener({
                let ids = ids.clone();
                move |p, _: &StepPrev, window, cx| p.step_preset(&ids, active_ix, -1, window, cx)
            }))
            .on_action(cx.listener(move |p, _: &StepNext, window, cx| {
                p.step_preset(&ids, active_ix, 1, window, cx)
            }))
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(5.0))
            .children(cards);

        let actions = self.preset_actions(window, cx);
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(div().px(px(4.0)).child(SectionLabel::new(&t, "Presets")))
            .child(grid)
            .child(actions);
        if let Some(m) = &self.message {
            let c = t.colors;
            let ty = t.typography;
            col = col.child(
                div()
                    .px(px(4.0))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(if m.error { c.error } else { c.muted })
                    .child(SharedString::from(m.text.clone())),
            );
        }
        col
    }

    fn preset_actions(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let this = cx.entity();
        if let Some(field) = self.naming.clone() {
            let (a, b) = (this.clone(), this);
            return div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(14.0))
                .pb(px(12.0))
                .child(field)
                .child(
                    Button::action("preset-save", &t, "Guardar")
                        .no_icon()
                        .on_click(move |_, window, cx| {
                            a.update(cx, |p, cx| p.confirm_naming(window, cx));
                        }),
                )
                .child(Button::ghost("preset-cancel", &t, "Cancelar").on_click(
                    move |_, window, cx| {
                        b.update(cx, |p, cx| p.cancel_naming(window, cx));
                    },
                ));
        }
        let (a, b, c) = (this.clone(), this.clone(), this);
        // The action button's shadow reaches ~16 px below it: room on the sides and under the
        // row so it never touches the ghost buttons or the next label.
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(14.0))
            .pb(px(12.0))
            .child(
                Button::action("preset-new", &t, "Guardar como preset…").on_click(
                    move |_, window, cx| a.update(cx, |p, cx| p.start_naming(window, cx)),
                ),
            )
            .child(
                Button::ghost("preset-export", &t, "Exportar")
                    .tooltip("Copia el layout como TOML al portapapeles")
                    .on_click(move |_, _, cx| b.update(cx, |p, cx| p.export(cx))),
            )
            .child(
                Button::ghost("preset-import", &t, "Importar")
                    .tooltip("Lee un preset en TOML del portapapeles")
                    .on_click(move |_, window, cx| c.update(cx, |p, cx| p.import(window, cx))),
            )
    }
}
