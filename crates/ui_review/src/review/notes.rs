//! A saved note as a card and the note editor.
//!
//! Moved out of `review.rs`.

use gpui::{AnyElement, Context, FontWeight, SharedString, div, prelude::*, px};
use theme::Radius;
use ui_kit::{Button, GhostButton, Icon, IconButton};

use crate::note::{Note, NoteState, Side};
use crate::tone::{Tone, ink};

use super::{Editor, ReviewView, state_colors};

impl ReviewView {
    pub(super) fn note_card(&self, note: &Note, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let id = note.id;
        let (pill_bg, pill_fg) = state_colors(&theme, note.state);
        let range = if note.start == note.end {
            format!("L{}", note.start)
        } else {
            format!("L{}\u{2013}{}", note.start, note.end)
        };
        let side_tag = if note.side == Side::Old {
            " · versión anterior"
        } else {
            ""
        };
        let ix = id.0 as usize;
        let mut actions = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0));
        match note.state {
            NoteState::Draft => {}
            NoteState::Sent => {
                actions = actions.child(
                    GhostButton::new(format!("review-resolve-{ix}"), &theme, "Resolver").on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.set_note_state(id, NoteState::Resolved, cx)
                        }),
                    ),
                );
            }
            NoteState::Resolved => {
                actions = actions.child(
                    GhostButton::new(format!("review-reopen-{ix}"), &theme, "Reabrir").on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.set_note_state(id, NoteState::Draft, cx)
                        }),
                    ),
                );
            }
        }
        actions = actions
            .child(
                IconButton::new(format!("review-edit-{ix}"), &theme, Icon::Edit)
                    .size(28.0)
                    .passthrough(true)
                    .tooltip("Editar nota")
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.edit_note(id, window, cx)),
                    ),
            )
            .child(
                IconButton::new(format!("review-del-{ix}"), &theme, Icon::Trash)
                    .size(28.0)
                    .passthrough(true)
                    .tooltip("Eliminar nota")
                    .on_click(cx.listener(move |this, _, _, cx| this.delete_note(id, cx))),
            );
        div()
            .w_full()
            .rounded(px(Radius::SM))
            .bg(c.surface_2)
            .px(px(14.0))
            .py(px(10.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .font_family(ty.ui_family)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_none()
                            .h(px(20.0))
                            .px(px(8.0))
                            .flex()
                            .items_center()
                            .rounded(px(Radius::CONTROL))
                            .bg(pill_bg)
                            .text_size(px(ty.ui_size_sm))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pill_fg)
                            .child(note.state.label()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child(SharedString::from(format!("{range}{side_tag}"))),
                    )
                    .when(note.stale, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(ink(&theme, Tone::Warning))
                                .child("Las líneas cambiaron"),
                        )
                    })
                    .child(actions),
            )
            .child(
                div()
                    .text_size(px(ty.ui_size_md))
                    .line_height(px(20.0))
                    .text_color(c.text)
                    .child(SharedString::from(note.text.clone())),
            )
            .into_any_element()
    }

    pub(super) fn editor_card(&self, ed: &Editor, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let range = if ed.start == ed.end {
            format!("línea {}", ed.start)
        } else {
            format!("líneas {}\u{2013}{}", ed.start, ed.end)
        };
        let title = if ed.editing.is_some() {
            format!("Editar nota · {range}")
        } else {
            format!("Nota en {range}")
        };
        div()
            .w_full()
            .rounded(px(Radius::SM))
            .bg(c.surface_2)
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .font_family(ty.ui_family)
            .child(div().text_size(px(ty.ui_size_sm)).font_weight(FontWeight::MEDIUM).text_color(c.muted).child(SharedString::from(title)))
            // The field draws its own box and focus ring.
            .child(ed.field.clone())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child("Ctrl+Intro guarda · Esc cancela · Mayús+clic en otra línea amplía el rango"),
                    )
                    .child(Button::tonal("review-note-cancel", &theme, "Cancelar").on_click(cx.listener(|this, _, _, cx| this.cancel_editor(cx))))
                    .child(Button::primary("review-note-save", &theme, "Guardar nota").on_click(cx.listener(|this, _, _, cx| this.save_editor(cx)))),
            )
            .into_any_element()
    }
}
