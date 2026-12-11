use std::collections::HashSet;

use gpui::{
    div, px, AnyElement, ClickEvent, Context, FontWeight, IntoElement, ParentElement, Render,
    SharedString, Styled, Window,
};
use panel_api::Icon;
use theme::Theme;
use ui_kit::{Button, ButtonSize, IconButton, JsonViewer};

use super::*;

/// The JSON tree of the last response, with its own expansion state so a click re-renders only it.
pub(super) struct JsonBody {
    theme: Theme,
    text: SharedString,
    expanded: HashSet<SharedString>,
}

impl JsonBody {
    pub(super) fn new(theme: Theme, text: String, _cx: &mut Context<Self>) -> Self {
        let mut expanded = HashSet::new();
        expanded.insert(SharedString::new_static("$"));
        Self {
            theme,
            text: text.into(),
            expanded,
        }
    }

    pub(super) fn set(&mut self, text: String, cx: &mut Context<Self>) {
        if self.text.as_ref() != text {
            self.text = text.into();
            self.expanded.clear();
            self.expanded.insert(SharedString::new_static("$"));
            cx.notify();
        }
    }
}

impl Render for JsonBody {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        JsonViewer::parse("http-json", &self.theme, self.text.as_ref())
            .expanded(self.expanded.clone())
            .on_toggle(move |path, open, _, cx| {
                entity.update(cx, |body, cx| {
                    if open {
                        body.expanded.insert(path);
                    } else {
                        body.expanded.remove(&path);
                    }
                    cx.notify();
                });
            })
            .w_full()
    }
}

impl HttpPanel {
    pub(super) fn header(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .min_w(px(0.))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_md))
                    .font_weight(FontWeight::MEDIUM)
                    .child("API"),
            )
            .child(div().flex_1().min_w(px(0.)).child(self.file_select.clone()))
            .child(
                IconButton::new("http-refresh", theme, Icon::History)
                    .size(28.0)
                    .icon_size(14.0)
                    .disabled(self.state.is_running())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.rescan(cx))),
            )
            .text_color(c.text)
            .into_any_element()
    }

    pub(super) fn toolbar(
        &self,
        theme: &Theme,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ty = theme.typography;
        let c = theme.colors;
        let running = self.state.is_running();
        let action: AnyElement = if running {
            Button::ghost("http-cancel", theme, "Cancelar")
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx)))
                .into_any_element()
        } else {
            Button::primary("http-run", theme, "Ejecutar")
                .size(ButtonSize::Sm)
                .disabled(self.state.selected().is_none())
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(index) = this.state.selected() {
                        this.run_index(index, cx);
                    }
                }))
                .into_any_element()
        };
        let imports = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .child(
                Button::ghost("http-import", theme, "Importar")
                    .size(ButtonSize::Sm)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.pick_import(false, cx)),
                    ),
            )
            .child(
                Button::ghost("http-import-folder", theme, "Carpeta")
                    .size(ButtonSize::Sm)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.pick_import(true, cx)),
                    ),
            )
            .child(
                Button::ghost("http-import-paste", theme, "Pegar")
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.import_clipboard(cx))),
            );
        let label = div()
            .flex_none()
            .whitespace_nowrap()
            .text_size(px(ty.ui_size_xs))
            .text_color(c.muted)
            .child("Entorno");
        if compact {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .min_w(px(0.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .min_w(px(0.))
                        .child(label)
                        .child(div().flex_1().min_w(px(0.)).child(self.env_select.clone())),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.))
                        .child(action)
                        .child(imports),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .min_w(px(0.))
                .child(label)
                .child(div().flex_1().min_w(px(0.)).child(self.env_select.clone()))
                .child(action)
                .child(imports)
                .into_any_element()
        }
    }
}
