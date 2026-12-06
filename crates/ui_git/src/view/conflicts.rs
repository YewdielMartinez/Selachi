//! "Resolver conflictos": the operation header, one card per block with both sides (and the
//! optional diff3 base) and the actions, plus the file preview and the confirmation cards.

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    Styled, Window, div, prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::{GhostButton, Pill, ScrollArea, Spinner};

use super::{ConflictConfirm, GitPanel};
use crate::model::ConflictState;
use crate::widgets::empty_state;
use git_svc::{Choice, ConflictBlock};

impl GitPanel {
    pub(super) fn conflict_view(&mut self, _window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let Some(view) = self.model.read(cx).conflict().cloned() else {
            return empty_state(&theme, "Sin conflictos", "No hay nada que resolver.");
        };
        let busy = view.loading || view.busy;
        let this = cx.entity();
        let model = self.model.clone();
        let mut items: Vec<AnyElement> = Vec::new();
        items.push(
            div()
                .flex_none()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    GhostButton::new("git-conflict-back", &theme, "‹ Cambios").on_click(
                        move |_, _, cx| {
                            model.update(cx, |m, cx| m.close_conflict(cx));
                        },
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(theme.typography.ui_size_lg))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.colors.text)
                        .child(view.operation_label()),
                )
                .child(
                    Pill::compact("git-conflict-count", &theme)
                        .label(match view.blocks.len() {
                            1 => "1 bloque".to_string(),
                            n => format!("{n} bloques"),
                        })
                        .active(!view.blocks.is_empty()),
                )
                .into_any_element(),
        );
        items.push(
            div()
                .flex_none()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .font_family(theme.typography.mono_family)
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(theme.colors.muted)
                        .whitespace_nowrap()
                        .child(view.path.display().to_string()),
                )
                .when(view.operation.is_some(), |d| {
                    let this_cont = this.clone();
                    let this_abort = this.clone();
                    d.child(
                        GhostButton::new("git-conflict-continue", &theme, "Continuar")
                            .tooltip("Terminar el merge / rebase con lo resuelto")
                            .disabled(busy)
                            .on_click(move |_, _, cx| {
                                this_cont.update(cx, |p, cx| {
                                    p.conflict_confirm = Some(ConflictConfirm::Continue);
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        GhostButton::new("git-conflict-abort", &theme, "Abortar")
                            .tooltip("Deshacer la operación en curso")
                            .disabled(busy)
                            .on_click(move |_, _, cx| {
                                this_abort.update(cx, |p, cx| {
                                    p.conflict_confirm = Some(ConflictConfirm::Abort);
                                    cx.notify();
                                });
                            }),
                    )
                })
                .into_any_element(),
        );
        if let Some(confirm) = self.conflict_confirm {
            items.push(self.confirm_card(confirm, &theme, cx));
        }
        if view.loading {
            items.push(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Spinner::new(theme.colors.accent))
                    .into_any_element(),
            );
        } else if let Some(error) = &view.error {
            items.push(
                div()
                    .w_full()
                    .p(px(8.0))
                    .rounded(px(Radius::CONTROL))
                    .bg(theme.colors.surface_1)
                    .text_size(px(theme.typography.ui_size_sm))
                    .text_color(theme.colors.error)
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        if !view.loading && view.blocks.is_empty() {
            items.push(self.resolved_card(&theme, &view, busy));
        }
        let stacked = self.width() < 560.0;
        for (i, block) in view.blocks.iter().enumerate() {
            items.push(self.conflict_block_card(&theme, &view, i, block, stacked, cx));
        }
        items.push(self.preview_card(&theme, &view, cx));
        let conflict_scroll = self.scroll_handle("git-conflict-scroll");
        div()
            .id("git-conflict-scroll")
            .debug_selector(|| "git-conflict-scroll".to_string())
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .child(
                ScrollArea::new("git-conflict-area", &theme)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .track_scroll(conflict_scroll)
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .pb(px(8.0))
                    .children(items),
            )
            .into_any_element()
    }

    fn confirm_card(
        &self,
        confirm: ConflictConfirm,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this_yes = cx.entity();
        let this_no = cx.entity();
        let (question, detail, yes) = match confirm {
            ConflictConfirm::Continue => (
                "¿Continuar la operación?",
                "Se cerrará el merge / rebase con los archivos resueltos.",
                "Sí, continuar",
            ),
            ConflictConfirm::Abort => (
                "¿Abortar la operación?",
                "Se deshará el merge / rebase y volverás al estado anterior.",
                "Sí, abortar",
            ),
        };
        let c = theme.colors;
        div()
            .flex_none()
            .w_full()
            .p(px(10.0))
            .rounded(px(Radius::MD))
            .bg(c.surface_1)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(theme.typography.ui_size_sm))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text)
                    .child(question),
            )
            .child(
                div()
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child(detail),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(
                        GhostButton::new("git-conflict-confirm-yes", theme, yes).on_click(
                            move |_, _, cx| {
                                this_yes.update(cx, |p, cx| {
                                    p.conflict_confirm = None;
                                    match confirm {
                                        ConflictConfirm::Continue => {
                                            p.model.update(cx, |m, cx| m.continue_conflict(cx))
                                        }
                                        ConflictConfirm::Abort => {
                                            p.model.update(cx, |m, cx| m.abort_conflict(cx))
                                        }
                                    }
                                    cx.notify();
                                });
                            },
                        ),
                    )
                    .child(
                        GhostButton::new("git-conflict-confirm-no", theme, "Cancelar").on_click(
                            move |_, _, cx| {
                                this_no.update(cx, |p, cx| {
                                    p.conflict_confirm = None;
                                    cx.notify();
                                });
                            },
                        ),
                    ),
            )
            .into_any_element()
    }

    fn resolved_card(&self, theme: &Theme, view: &ConflictState, busy: bool) -> AnyElement {
        let model = self.model.clone();
        let c = theme.colors;
        div()
            .flex_none()
            .w_full()
            .p(px(10.0))
            .rounded(px(Radius::MD))
            .bg(c.surface_1)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(theme.typography.ui_size_sm))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text)
                    .child(if view.resolved {
                        "Archivo marcado como resuelto"
                    } else {
                        "Archivo sin bloques de conflicto"
                    }),
            )
            .child(
                div()
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child(if view.resolved {
                        "Ya está en el índice. Pulsa «Continuar» para cerrar la operación."
                            .to_string()
                    } else {
                        format!(
                            "Marca `{}` como resuelto (git add) para cerrar la operación.",
                            view.path.display()
                        )
                    }),
            )
            .child(
                GhostButton::new("git-conflict-mark", theme, "Marcar resuelto")
                    .disabled(busy || view.resolved)
                    .on_click(move |_, _, cx| model.update(cx, |m, cx| m.mark_resolved(cx))),
            )
            .into_any_element()
    }

    fn conflict_block_card(
        &self,
        theme: &Theme,
        view: &ConflictState,
        index: usize,
        block: &ConflictBlock,
        stacked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme.colors;
        let busy = view.loading || view.busy;
        let this = cx.entity();
        let resolve = |choice: Choice, label: &'static str, id: &str| -> AnyElement {
            let model = self.model.clone();
            let tooltip = match choice {
                Choice::Ours => "Dejar el lado de la rama actual",
                Choice::Theirs => "Dejar el lado de la otra rama",
                Choice::Both => "Dejar los dos lados, lo mío primero",
                Choice::TheirsThenOurs => "Dejar los dos lados, lo suyo primero",
                Choice::Custom(_) => "Texto propio",
            };
            GhostButton::new(
                SharedString::from(format!("git-cf-{index}-{id}")),
                theme,
                label,
            )
            .tooltip(tooltip)
            .disabled(busy)
            .on_click(move |_, _, cx| {
                model.update(cx, |m, cx| m.resolve_block(index, choice.clone(), cx));
            })
            .into_any_element()
        };
        let base_open = self.conflict_base.contains(&index);
        let mut card = div()
            .flex_none()
            .w_full()
            .p(px(8.0))
            .rounded(px(Radius::MD))
            .bg(c.surface_1)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_sm))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.text)
                            .child(format!("Bloque {}", index + 1)),
                    )
                    .child(
                        Pill::compact(SharedString::from(format!("git-cf-ours-{index}")), theme)
                            .label(format!("Mío: {}", view.ours_side(block))),
                    )
                    .child(
                        Pill::compact(SharedString::from(format!("git-cf-theirs-{index}")), theme)
                            .label(format!("Suyo: {}", view.theirs_side(block))),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .when(stacked, |d| d.flex_col().gap(px(6.0)))
                    .when(!stacked, |d| d.flex_row().gap(px(8.0)))
                    .child(side(
                        theme,
                        SharedString::from(format!("git-cf-{index}-ours")),
                        "Lo mío",
                        &view.ours_side(block),
                        &block.ours,
                    ))
                    .child(side(
                        theme,
                        SharedString::from(format!("git-cf-{index}-theirs")),
                        "Lo suyo",
                        &view.theirs_side(block),
                        &block.theirs,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(2.0))
                    .child(resolve(Choice::Ours, "Quedarme con lo mío", "ours"))
                    .child(resolve(Choice::Theirs, "Con lo suyo", "theirs"))
                    .child(resolve(Choice::Both, "Ambos", "both"))
                    .child(resolve(
                        Choice::TheirsThenOurs,
                        "Suyo y luego mío",
                        "theirs-ours",
                    ))
                    .child({
                        let model = self.model.clone();
                        GhostButton::new(
                            SharedString::from(format!("git-cf-agent-{index}")),
                            theme,
                            "Resolver con agente",
                        )
                        .tooltip("Enviar el bloque a un agente con 20 líneas de contexto")
                        .disabled(busy)
                        .on_click(move |_, _, cx| {
                            model.update(cx, |m, cx| m.resolve_with_agent(index, cx));
                        })
                    })
                    .when(block.base.is_some(), |d| {
                        let this = this.clone();
                        d.child(
                            GhostButton::new(
                                SharedString::from(format!("git-cf-base-{index}")),
                                theme,
                                if base_open {
                                    "Ocultar base"
                                } else {
                                    "Ver base"
                                },
                            )
                            .on_click(move |_, _, cx| {
                                this.update(cx, |p, cx| {
                                    if !p.conflict_base.insert(index) {
                                        p.conflict_base.remove(&index);
                                    }
                                    cx.notify();
                                });
                            }),
                        )
                    }),
            );
        if base_open && let Some(base) = &block.base {
            card = card.child(side(
                theme,
                SharedString::from(format!("git-cf-{index}-base")),
                "Base",
                block.base_label.as_deref().unwrap_or("ancestro común"),
                base,
            ));
        }
        card.into_any_element()
    }

    fn preview_card(
        &mut self,
        theme: &Theme,
        view: &ConflictState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity();
        let c = theme.colors;
        let mut card = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(6.0))
            .child(
                GhostButton::new("git-cf-preview", theme, {
                    if self.conflict_preview {
                        "Ocultar vista previa"
                    } else {
                        "Vista previa del archivo"
                    }
                })
                .on_click(move |_, _, cx| {
                    this.update(cx, |p, cx| {
                        p.conflict_preview = !p.conflict_preview;
                        cx.notify();
                    });
                }),
            );
        if self.conflict_preview {
            card = card.child(
                ScrollArea::new("git-cf-preview-text", theme)
                    .w_full()
                    .max_h(px(260.0))
                    .p(px(8.0))
                    .rounded(px(Radius::CONTROL))
                    .bg(c.surface_0)
                    .font_family(theme.typography.mono_family)
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.text)
                    .children(
                        view.text
                            .lines()
                            .map(|line| div().whitespace_nowrap().child(line.to_string())),
                    ),
            );
        }
        card.into_any_element()
    }
}

fn side(theme: &Theme, id: SharedString, title: &str, branch: &str, text: &str) -> AnyElement {
    let c = theme.colors;
    let text_id = SharedString::from(format!("{id}-text"));
    let text = if text.is_empty() { "(vacío)" } else { text };
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(c.muted)
                .child(format!("{title} ({branch})")),
        )
        .child(
            ScrollArea::new(text_id, theme)
                .w_full()
                .max_h(px(180.0))
                .p(px(6.0))
                .rounded(px(Radius::CHIP))
                .bg(c.surface_0)
                .font_family(theme.typography.mono_family)
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(c.text)
                .children(
                    text.lines()
                        .map(|line| div().whitespace_nowrap().child(line.to_string())),
                ),
        )
        .into_any_element()
}
