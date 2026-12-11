//! Review comments under the PR block: the inline ones (`path:line`, author, text) and the
//! top-level reviews / comments, each with "Mandar al agente". The comments are read when the PR
//! block is first painted expanded and again on its "Actualizar" (see `model::reviews`).

use std::time::SystemTime;

use git_svc::{InlineComment, PrDiscussionItem, ReviewKind};
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::*, px,
};
use theme::Radius;
use ui_kit::{GhostButton, Spinner, Tooltip};

use crate::fmt::{plural, relative_time, truncate_end, unix_secs};
use crate::model::ReviewsView;
use crate::widgets::tag;

use super::GitPanel;

/// Comments of each kind listed before "Mostrar todos".
const SHOWN: usize = 8;
/// Lines of a comment body painted (the agent gets the whole text).
const BODY_LINES: usize = 6;

fn kind_label(k: ReviewKind) -> &'static str {
    match k {
        ReviewKind::Approved => "aprobó",
        ReviewKind::ChangesRequested => "pidió cambios",
        ReviewKind::Commented => "revisó",
        ReviewKind::Dismissed => "revisión descartada",
        ReviewKind::Comment => "comentó",
    }
}

/// First lines of a comment, long ones cut.
fn excerpt(body: &str) -> String {
    let mut lines: Vec<&str> = body.lines().collect();
    let cut = lines.len() > BODY_LINES;
    lines.truncate(BODY_LINES);
    let text = lines.join("\n");
    if cut {
        format!("{}…", truncate_end(&text, 600))
    } else {
        truncate_end(&text, 600)
    }
}

impl GitPanel {
    /// "Comentarios de revisión" of PR `number`.
    pub(super) fn reviews_block(&mut self, number: u64, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let view = self.model.read(cx).reviews_view(number).clone();
        let title = |text: String| {
            div()
                .w_full()
                .flex_none()
                .pt(px(6.0))
                .text_size(px(theme.typography.ui_size_sm))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.muted)
                .child(text)
                .into_any_element()
        };
        let note = |text: &str| {
            div()
                .text_size(px(theme.typography.ui_size_sm))
                .text_color(c.muted)
                .child(text.to_owned())
                .into_any_element()
        };
        let reviews = match view {
            ReviewsView::Idle => {
                // First time the block is painted expanded: ask (after this frame).
                let model = self.model.clone();
                cx.defer(move |cx| model.update(cx, |m, cx| m.ensure_reviews(cx)));
                return vec![
                    title("Comentarios de revisión".into()),
                    note("Cargando comentarios…"),
                ];
            }
            ReviewsView::Loading => {
                return vec![
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(Spinner::new(c.accent))
                        .child(
                            div()
                                .text_size(px(theme.typography.ui_size_sm))
                                .text_color(c.muted)
                                .child("Cargando comentarios de revisión…"),
                        )
                        .into_any_element(),
                ];
            }
            ReviewsView::Failed => {
                return vec![note("No se pudieron leer los comentarios de revisión.")];
            }
            ReviewsView::Ready(r) => r,
        };
        let mut out = vec![title(format!(
            "Comentarios de revisión · {}",
            plural(
                reviews.inline.len() + reviews.discussion.len(),
                "comentario",
                "comentarios"
            )
        ))];
        if reviews.is_empty() {
            out.push(note("Nadie ha comentado este PR todavía."));
            return out;
        }
        if !reviews.inline_known || !reviews.discussion_known {
            out.push(note(
                "Una de las consultas falló: la lista puede estar incompleta.",
            ));
        }
        let now = unix_secs(SystemTime::now());
        let all = self.comments_all;
        let limit = if all { usize::MAX } else { SHOWN };
        for (i, item) in reviews.discussion.iter().enumerate().take(limit) {
            out.push(self.discussion_row(i, item, now));
        }
        for comment in reviews.inline.iter().take(limit) {
            out.push(self.inline_row(comment, now));
        }
        let total = reviews.inline.len().max(reviews.discussion.len());
        if total > SHOWN {
            out.push(
                GhostButton::new(
                    "git-comments-all",
                    &theme,
                    if all {
                        "Mostrar menos".to_string()
                    } else {
                        "Mostrar todos".to_string()
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.comments_all = !this.comments_all;
                    cx.notify();
                }))
                .into_any_element(),
            );
        }
        out
    }

    fn comment_card(&self) -> gpui::Div {
        let c = self.ctx.theme.colors;
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .p(px(8.0))
            .rounded(px(Radius::PILL))
            .bg(c.surface_2)
    }

    fn discussion_row(&self, index: usize, item: &PrDiscussionItem, now: i64) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let model = self.model.clone();
        let mut buttons = div().flex().flex_row().gap(px(2.0));
        if !item.body.is_empty() {
            buttons = buttons.child(
                GhostButton::new(
                    SharedString::from(format!("git-rc-d-agent-{index}")),
                    &theme,
                    "Mandar al agente",
                )
                .tooltip("Envía este comentario al chat para que el agente lo atienda")
                .on_click(move |_, _, cx| {
                    model.update(cx, |m, cx| m.send_discussion_to_agent(index, cx))
                }),
            );
        }
        self.comment_card()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_md))
                            .text_color(c.text)
                            .child(format!("@{} {}", item.author, kind_label(item.kind))),
                    )
                    .when_some(item.time, |d, t| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(theme.typography.ui_size_xs))
                                .text_color(c.muted)
                                .child(relative_time(t, now)),
                        )
                    }),
            )
            .when(!item.body.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(theme.typography.ui_size_sm))
                        .text_color(c.text)
                        .child(excerpt(&item.body)),
                )
            })
            .child(buttons)
            .into_any_element()
    }

    fn inline_row(&self, comment: &InlineComment, now: i64) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.is_compact();
        let (m_open, m_agent) = (self.model.clone(), self.model.clone());
        let (path, line, id) = (comment.path.clone(), comment.line, comment.id);
        let location = truncate_end(&comment.location(), if compact { 30 } else { 52 });
        let card = self
            .comment_card()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("git-rc-loc-{id}")))
                            .block_mouse_except_scroll()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .font_family(theme.typography.mono_family)
                            .text_size(px(theme.typography.ui_size_sm))
                            .text_color(c.accent)
                            .tooltip(Tooltip::text(&theme, "Abrir el archivo en esa línea"))
                            .on_click(move |_, _, cx| {
                                m_open.update(cx, |m, cx| m.open_review_location(&path, line, cx))
                            })
                            .child(location),
                    )
                    .when(comment.outdated, |d| d.child(tag(&theme, "desactualizado")))
                    .when_some(comment.time, |d, t| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(theme.typography.ui_size_xs))
                                .text_color(c.muted)
                                .child(relative_time(t, now)),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child(format!("@{}", comment.author)),
            )
            .child(
                div()
                    .text_size(px(theme.typography.ui_size_sm))
                    .text_color(c.text)
                    .child(excerpt(&comment.body)),
            )
            .child(
                div().flex().flex_row().gap(px(2.0)).child(
                    GhostButton::new(
                        SharedString::from(format!("git-rc-agent-{id}")),
                        &theme,
                        "Mandar al agente",
                    )
                    .tooltip("Envía este comentario al chat para que el agente lo atienda")
                    .on_click(move |_, _, cx| {
                        m_agent.update(cx, |m, cx| m.send_inline_comment_to_agent(id, cx))
                    }),
                ),
            );
        // A reply sits indented under the comment it answers.
        if comment.reply_to.is_some() {
            div()
                .w_full()
                .flex_none()
                .pl(px(14.0))
                .child(card)
                .into_any_element()
        } else {
            card.into_any_element()
        }
    }
}
