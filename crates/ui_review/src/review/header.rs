//! The header row (counts, refresh, send) and the empty-state message.
//!
//! Moved out of `review.rs`.

use gpui::{AnyElement, Context, FontWeight, SharedString, div, prelude::*, px};
use theme::Radius;
use ui_kit::{ActionButton, EmptyState, GhostButton, Icon, IconButton};

use super::{ReviewView, plural};

impl ReviewView {
    fn chip(&self, text: impl Into<SharedString>) -> gpui::Div {
        let c = self.theme.colors;
        div()
            .flex_none()
            .h(px(22.0))
            .px(px(9.0))
            .flex()
            .items_center()
            .rounded(px(Radius::CONTROL))
            .bg(c.surface_3)
            .text_size(px(self.theme.typography.ui_size_sm))
            .text_color(c.muted)
            .child(text.into())
    }

    pub(super) fn header(&self, cx: &mut Context<Self>, compact: bool) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let (total, drafts) = self.counts();
        let (added, removed) = self
            .files
            .iter()
            .fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
        let files_open = self.files_open.unwrap_or(!compact);

        let make_chips = || {
            let mut chips = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0));
            if !self.files.is_empty() {
                chips = chips
                    .child(self.chip(plural(self.files.len(), "archivo", "archivos")))
                    .child(self.chip(format!("+{added} \u{2212}{removed}")));
            }
            chips = chips.child(self.chip(plural(total, "nota", "notas")));
            if total > 0 && drafts != total {
                chips = chips.child(self.chip(plural(drafts, "borrador", "borradores")));
            }
            chips
        };

        let send_hint = if drafts == 0 {
            "Haz clic en el número de una línea para escribir una nota".to_string()
        } else {
            format!("Envía {} al agente", plural(drafts, "nota", "notas"))
        };
        let row = div()
            .w_full()
            .min_h(px(52.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(
                IconButton::new("review-files-toggle", &theme, Icon::Files)
                    .active(files_open)
                    .tooltip(if files_open {
                        "Ocultar archivos"
                    } else {
                        "Mostrar archivos"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.files_open = Some(!files_open);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_lg))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child(SharedString::from(self.source.title())),
                    )
                    .when(!compact, |d| d.child(make_chips())),
            )
            .child({
                let mut refresh = GhostButton::new(
                    "review-refresh",
                    &theme,
                    if self.loading {
                        "Leyendo..."
                    } else {
                        "Actualizar"
                    },
                )
                .tooltip("Vuelve a leer los cambios; las notas siguen a sus líneas");
                if !self.loading {
                    refresh = refresh.on_click(cx.listener(|this, _, _, cx| this.refresh(cx)));
                }
                refresh
            })
            .child(
                ActionButton::new("review-send", &theme, "Enviar al agente")
                    .icon(Icon::Send)
                    .disabled(drafts == 0)
                    .tooltip(send_hint)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.send(cx);
                    })),
            );
        div()
            .flex_none()
            .px(px(16.0))
            .py(px(8.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .font_family(ty.ui_family)
            .child(row)
            .when(compact, |d| d.child(make_chips()))
            .into_any_element()
    }

    pub(super) fn message(&self, glyph: Icon, text: impl Into<SharedString>) -> AnyElement {
        EmptyState::new(&self.theme, text)
            .icon(glyph)
            .fill(true)
            .into_any_element()
    }
}
