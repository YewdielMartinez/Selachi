//! The card of a pending permission request: what the agent wants to run in a mono block that
//! wraps fully, "Rechazar" and a split "Permitir una vez" whose chevron offers "Permitir siempre
//! en este hilo".

use chat_core::ApprovalDecision;
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, IntoElement, ParentElement as _, SharedString,
    Styled as _, Window, div, prelude::*, px,
};
use theme::Radius;
use ui_kit::{Button, ContextMenu, Icon, IconButton, MenuItem, icon};

use crate::chat_view::ChatView;
use crate::rows::RowKey;

/// Tallest the command block grows before it scrolls.
const DETAIL_MAX_H: f32 = 240.0;

impl ChatView {
    pub(crate) fn permission_card(
        &mut self,
        key: &RowKey,
        id: usize,
        request_id: &str,
        tool: &str,
        detail: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let _ = window;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (a, d, s) = (
            request_id.to_string(),
            request_id.to_string(),
            request_id.to_string(),
        );
        let more = self.msg_menus.entry(key.clone()).or_default().clone();
        let this = cx.entity();
        let always = MenuItem::action(format!("always-{id}"), "Permitir siempre en este hilo")
            .icon(Icon::Check)
            .on_select(move |_, cx| {
                let s = s.clone();
                this.update(cx, |v, cx| v.approve(&s, ApprovalDecision::Always, cx))
            });
        let more_click = more.clone();
        let chevron = ContextMenu::new(format!("perm-more-ctx-{id}"), &t)
            .handle(&more.handle)
            .items([always])
            .target(
                more.wrap(
                    IconButton::new(format!("perm-more-{id}"), &t, Icon::ChevronDown)
                        .size(32.0)
                        .tooltip("Más opciones")
                        .on_click(move |_, window, _| more_click.toggle(window)),
                ),
            );
        div()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .my(px(8.0))
            .p(px(14.0))
            .rounded(px(Radius::MD))
            .bg(c.surface_1)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child(icon(Icon::Alert, 16.0, t.colors.warning))
                    .child(div().flex_1().min_w_0().child(SharedString::from(format!(
                        "¿Permitir que el agente use {tool}?"
                    )))),
            )
            .when(!detail.trim().is_empty(), |el| {
                el.child(
                    div()
                        .id(("perm-detail", id))
                        .w_full()
                        .min_w_0()
                        .max_h(px(DETAIL_MAX_H))
                        .overflow_y_scroll()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(Radius::MD))
                        .bg(c.surface_2)
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .whitespace_normal()
                        .child(SharedString::from(detail.to_string())),
                )
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::ghost(format!("deny-{id}"), &t, "Rechazar").on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.approve(&d, ApprovalDecision::Deny, cx)
                            },
                        )),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                Button::primary(format!("approve-{id}"), &t, "Permitir una vez")
                                    .icon(Icon::Check)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.approve(&a, ApprovalDecision::Allow, cx)
                                    })),
                            )
                            .child(
                                div()
                                    .rounded(px(Radius::MD))
                                    .bg(c.surface_3)
                                    .child(crate::widgets::MoreMenu::slot(32.0, chevron)),
                            ),
                    ),
            )
            .into_any_element()
    }
}
