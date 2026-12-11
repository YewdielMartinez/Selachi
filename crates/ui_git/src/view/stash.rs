//! The "Stash" section: the stashes of the repository with save / apply / pop / drop. Collapsed
//! until opened; opening it (or "Actualizar") is what reads `git stash list`.

use std::time::SystemTime;

use gpui::{AnyElement, Context, SharedString, Window, div, prelude::*, px};
use theme::Radius;
use ui_kit::{Button, GhostButton, Spinner};

use crate::cmd::Slot;
use crate::fmt::{relative_time, truncate_middle, unix_secs};
use crate::model::StashView;
use crate::widgets::{empty_state, gate_card, mini_button, section_header, tag};

use super::GitPanel;

const KEY: &str = "stash";

impl GitPanel {
    /// The section starts collapsed; expanding it reads the list.
    pub(crate) fn toggle_stash(&mut self, cx: &mut Context<Self>) {
        self.toggle(KEY, cx);
        if !self.collapsed.contains(KEY) {
            self.model.update(cx, |m, cx| m.ensure_stashes(cx));
        }
    }

    /// Opens or closes the "Guardar…" form.
    pub(crate) fn toggle_stash_form(&mut self, cx: &mut Context<Self>) {
        self.stash_new = !self.stash_new;
        cx.notify();
    }

    fn save_stash(&mut self, cx: &mut Context<Self>) {
        let message = self.stash_msg.read(cx).text().trim().to_string();
        let untracked = self.stash_untracked;
        self.model
            .update(cx, |m, cx| m.stash_save(&message, untracked, cx));
        self.stash_msg.update(cx, |f, cx| f.set_text("", cx));
        self.stash_new = false;
        cx.notify();
    }

    /// Called by the Enter key of the message field.
    pub(super) fn submit_stash(&mut self, cx: &mut Context<Self>) {
        if self.stash_new {
            self.save_stash(cx);
        }
    }

    pub(super) fn stash_block(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.is_compact();
        let collapsed = self.collapsed.contains(KEY);
        let view = self.model.read(cx).stash_view().clone();
        let count = match &view {
            StashView::Ready(l) => Some(l.len()),
            _ => None,
        };
        let mut out: Vec<AnyElement> = Vec::new();

        let mut head = div()
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .child(div().flex_1().min_w_0().child(section_header(
                KEY,
                &theme,
                "Stash",
                count,
                collapsed,
                cx.listener(|this, _, _, cx| this.toggle_stash(cx)),
                None,
            )));
        if !collapsed {
            let model = self.model.clone();
            head = head
                .when(view == StashView::Loading, |d| {
                    d.child(Spinner::new(c.accent))
                })
                .child(mini_button(
                    "git-stash-refresh",
                    &theme,
                    "↻",
                    "Actualizar la lista de stashes",
                    move |_, _, cx| model.update(cx, |m, cx| m.load_stashes(cx)),
                ))
                .child(
                    GhostButton::new("git-stash-new", &theme, "Guardar…")
                        .tooltip("Guarda los cambios actuales en un stash y deja el árbol limpio")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_stash_form(cx))),
                );
        }
        out.push(head.into_any_element());
        if collapsed {
            return out;
        }
        // The list may have been dropped (another repository): read it again on the next frame.
        if view == StashView::Idle {
            let model = self.model.clone();
            cx.defer(move |cx| model.update(cx, |m, cx| m.ensure_stashes(cx)));
        }

        if self.stash_new {
            let untracked = self.stash_untracked;
            out.push(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(self.input_box(&self.stash_msg.clone(), false, window, cx))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Button::tonal(
                                    "git-stash-untracked",
                                    &theme,
                                    if untracked {
                                        "Incluir sin seguimiento: sí"
                                    } else {
                                        "Incluir sin seguimiento: no"
                                    },
                                )
                                .tooltip("Con «sí» también guarda los archivos nuevos que git aún no sigue (--include-untracked)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.stash_untracked = !this.stash_untracked;
                                    cx.notify();
                                })),
                            )
                            .child(
                                Button::primary("git-stash-save", &theme, "Guardar stash")
                                    .on_click(cx.listener(|this, _, _, cx| this.save_stash(cx))),
                            ),
                    )
                    .into_any_element(),
            );
        }
        let gate = self.model.read(cx).gate().clone();
        if let Some(card) = gate_card(&theme, &gate, Slot::Stash, &self.model) {
            out.push(card);
        }

        let list = match &view {
            StashView::Idle | StashView::Loading => {
                out.push(empty_state(&theme, "Leyendo stashes…", ""));
                return out;
            }
            StashView::Failed(e) => {
                out.push(empty_state(&theme, "No se pudo leer la lista", e));
                return out;
            }
            StashView::Ready(l) if l.is_empty() => {
                out.push(empty_state(
                    &theme,
                    "Sin stashes",
                    "«Guardar…» aparta los cambios actuales para volver a ellos después.",
                ));
                return out;
            }
            StashView::Ready(l) => l.clone(),
        };
        let now = unix_secs(SystemTime::now());
        let busy = self.model.read(cx).gate().is_busy();
        let read_only = self.model.read(cx).is_read_only();
        for entry in list.iter() {
            let key = entry.index;
            let label = truncate_middle(&entry.message, if compact { 26 } else { 44 });
            let mut buttons = div().flex().flex_row().flex_wrap().gap(px(2.0));
            for (id, text, tip, mode) in [
                (
                    "apply",
                    "Aplicar",
                    "Aplica los cambios y conserva el stash en la lista",
                    0,
                ),
                (
                    "pop",
                    if compact {
                        "Aplicar y quitar"
                    } else {
                        "Aplicar y quitar de la lista"
                    },
                    "Aplica los cambios y borra el stash (git stash pop)",
                    1,
                ),
                (
                    "drop",
                    "Eliminar…",
                    "Borra el stash sin aplicarlo; pide confirmación",
                    2,
                ),
            ] {
                let (model, e) = (self.model.clone(), entry.clone());
                buttons = buttons.child(
                    GhostButton::new(
                        SharedString::from(format!("stash-{id}-{key}")),
                        &theme,
                        text,
                    )
                    .tooltip(tip)
                    .on_click(move |_, _, cx| {
                        if busy || read_only {
                            return;
                        }
                        model.update(cx, |m, cx| match mode {
                            0 => m.stash_apply(&e, false, cx),
                            1 => m.stash_apply(&e, true, cx),
                            _ => m.stash_drop(&e, cx),
                        })
                    }),
                );
            }
            out.push(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .p(px(8.0))
                    .rounded(px(Radius::PILL))
                    .bg(c.surface_2)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(theme.typography.ui_size_md))
                                    .text_color(c.text)
                                    .child(label),
                            )
                            .when(!entry.branch.is_empty(), |d| {
                                d.child(tag(&theme, truncate_middle(&entry.branch, 18)))
                            })
                            .when_some(entry.time, |d, t| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_size(px(theme.typography.ui_size_xs))
                                        .text_color(c.muted)
                                        .child(relative_time(t, now)),
                                )
                            }),
                    )
                    .child(buttons)
                    .into_any_element(),
            );
        }
        out
    }
}
