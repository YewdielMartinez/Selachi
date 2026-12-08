use super::*;

pub(super) fn mono_preview(theme: &Theme, id: SharedString, text: &str) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    ScrollArea::new(id, theme)
        .w_full()
        .max_h(px(220.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(Radius::CONTROL))
        .bg(c.surface_2)
        .font_family(ty.mono_family)
        .text_size(px(ty.ui_size_sm))
        .text_color(c.text)
        .child(SharedString::from(text.to_string()))
        .into_any_element()
}
pub(super) fn agent_options() -> Vec<(String, String, bool)> {
    let mut v: Vec<(String, String, bool)> = vec![("".into(), "El del perfil".into(), false)];
    v.extend(
        DELEGATE_AGENTS
            .iter()
            .map(|(id, l)| ((*id).to_string(), (*l).to_string(), false)),
    );
    v
}

impl TeamsEditor {
    // ----- widgets ----------------------------------------------------------------------------

    pub(super) fn btn(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        label: &str,
        ghost: bool,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let this = cx.entity();
        let on = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            this.update(cx, |s, cx| f(s, cx));
        };
        if ghost {
            GhostButton::new(id, &self.theme, label.to_string())
                .on_click(on)
                .into_any_element()
        } else {
            Button::tonal(id, &self.theme, label.to_string())
                .on_click(on)
                .into_any_element()
        }
    }

    pub(super) fn select(
        &mut self,
        cx: &mut Context<Self>,
        id: &'static str,
        options: Vec<(String, String, bool)>,
        selected: &str,
        f: impl Fn(&mut Self, &str, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let theme = self.theme;
        let to_opts = |o: &[(String, String, bool)]| -> Vec<SelectOption> {
            o.iter()
                .map(|(v, l, dis)| SelectOption::new(v.clone(), l.clone()).disabled(*dis))
                .collect()
        };
        let entity = match self.selects.get_mut(id) {
            Some(slot) => {
                if slot.options != options {
                    slot.options = options.clone();
                    slot.entity
                        .update(cx, |s, cx| s.set_options(to_opts(&options), cx));
                }
                slot.entity.update(cx, |s, cx| {
                    s.set_theme(theme, cx);
                    s.select_value(selected, cx);
                });
                slot.entity.clone()
            }
            None => {
                let entity = cx.new(|cx| {
                    Select::new(id, theme, cx)
                        .options(to_opts(&options))
                        .with_value(selected)
                        .width(240.0)
                });
                let sub = cx.subscribe(&entity, move |this, select, ev: &SelectEvent, cx| {
                    let SelectEvent::Changed(_) = ev;
                    if let Some(v) = select.read(cx).value().cloned() {
                        f(this, &v, cx);
                    }
                });
                self.selects.insert(
                    id,
                    SelectSlot {
                        entity: entity.clone(),
                        options,
                        _sub: sub,
                    },
                );
                entity
            }
        };
        entity.into_any_element()
    }

    pub(super) fn input(&self, f: &Entity<TextField>, width: f32) -> AnyElement {
        div()
            .w(px(width))
            .max_w_full()
            .flex()
            .child(f.clone())
            .into_any_element()
    }

    pub(super) fn chips(&self, cx: &mut Context<Self>, list: &'static str, items: &[String]) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut wrap = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.0));
        for (i, item) in items.iter().enumerate() {
            let this = cx.entity();
            wrap = wrap.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(24.0))
                    .pl(px(9.0))
                    .pr(px(4.0))
                    .rounded(px(Radius::CHIP))
                    .bg(c.surface_3)
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.text)
                    .child(SharedString::from(item.clone()))
                    .child(
                        div()
                            .id(SharedString::from(format!("team-chip-x-{list}-{i}")))
                            .size(px(16.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(Radius::CHIP))
                            .cursor_pointer()
                            .hover(|s| s.bg(c.surface_4))
                            .on_click(move |_, _, cx| {
                                this.update(cx, |s, cx| s.remove_item(list, i, cx))
                            })
                            .child(icon(Icon::Close, 12.0, c.muted)),
                    ),
            );
        }
        wrap.into_any_element()
    }
}
