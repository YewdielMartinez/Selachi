//! The end-of-turn summary card: what the last turn did, computed locally by
//! [`chat_core::turn_summary`] from its events (files, commands, tests, pending tasks, images).
//! This module only paints it and handles its collapse toggle.

use std::path::PathBuf;

use chat_core::turn_summary::TurnSummary;
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, IntoElement, ObjectFit, ParentElement as _,
    SharedString, Styled as _, Window, div, img, prelude::*, px,
};
use theme::Radius;
use ui_kit::{Icon, Tooltip, icon};

use crate::chat_view::ChatView;
use crate::rows::RowKey;
use crate::util::format_duration_ms;

impl ChatView {
    /// The summary card of the last turn (collapsed header + expandable detail).
    pub(crate) fn turn_summary_el(
        &mut self,
        key: &RowKey,
        s: &TurnSummary,
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let id = crate::row_view::row_id(key);
        let toggle_key = key.clone();

        let mut headline = Vec::new();
        if !s.files.is_empty() {
            headline.push(format!("{} archivos", s.files.len()));
        }
        if !s.commands.is_empty() {
            headline.push(format!("{} comandos", s.commands.len()));
        }
        if !s.tests.is_empty() {
            let passed = s.tests.iter().filter(|x| x.ok).count();
            headline.push(format!("{passed}/{} tests", s.tests.len()));
        }
        if !s.pending.is_empty() {
            headline.push(format!("{} pendientes", s.pending.len()));
        }
        if !s.images.is_empty() {
            headline.push(format!("{} imágenes", s.images.len()));
        }

        let mut card = div()
            .id(("turn-summary", id))
            .debug_selector(move || format!("turn-summary-{id}"))
            .w_full()
            .min_w_0()
            .my(px(8.0))
            .rounded(px(Radius::MD))
            .border_1()
            .border_color(c.outline_soft)
            .bg(c.surface_1)
            .flex()
            .flex_col()
            .overflow_hidden();

        card = card.child(
            div()
                .id(("summary-head", id))
                .w_full()
                .px(px(12.0))
                .py(px(9.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.toggle(&toggle_key, cx)
                }))
                .child(icon(
                    if expanded {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    },
                    14.0,
                    c.muted,
                ))
                .child(icon(
                    if s.has_failure() {
                        Icon::Alert
                    } else {
                        Icon::CheckCircle
                    },
                    16.0,
                    if s.has_failure() {
                        c.error
                    } else {
                        c.success
                    },
                ))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.text)
                        .child("Resumen del turno"),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(headline.join(" · "))),
                ),
        );

        if !expanded {
            return card.into_any_element();
        }

        if !s.files.is_empty() {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(s.files.iter().map(|f| {
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(ty.ui_size_sm))
                            .child(icon(Icon::Edit, 13.0, c.muted))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_color(c.text)
                                    .child(SharedString::from(f.path.clone())),
                            )
                            .when_some(f.adds, |d, a| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_color(c.success)
                                        .child(format!("+{a}")),
                                )
                            })
                            .when_some(f.dels, |d, x| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_color(c.error)
                                        .child(format!("−{x}")),
                                )
                            })
                    })),
            );
        }

        if !s.commands.is_empty() {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(s.commands.iter().map(|cmd| {
                        let color = if cmd.ok { c.muted } else { c.error };
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(ty.ui_size_sm))
                            .child(icon(
                                if cmd.ok {
                                    Icon::Terminal
                                } else {
                                    Icon::Alert
                                },
                                13.0,
                                color,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .font_family(ty.mono_family)
                                    .text_color(c.text)
                                    .child(SharedString::from(cmd.command.clone())),
                            )
                            .when_some(cmd.exit, |d, code| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_color(color)
                                        .child(format!("exit {code}")),
                                )
                            })
                            .when_some(cmd.duration_ms, |d, ms| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_color(c.outline)
                                        .child(format_duration_ms(ms)),
                                )
                            })
                    })),
            );
        }

        if !s.tests.is_empty() {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(s.tests.iter().map(|test| {
                        let (icol, color) = if test.ok {
                            (Icon::CheckCircle, c.success)
                        } else {
                            (Icon::Alert, c.error)
                        };
                        let mut meta = String::new();
                        if let Some(p) = test.passed {
                            meta.push_str(&format!("{p} pasaron"));
                        }
                        if let Some(f) = test.failed {
                            if !meta.is_empty() {
                                meta.push_str(" · ");
                            }
                            meta.push_str(&format!("{f} fallaron"));
                        }
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(ty.ui_size_sm))
                            .child(icon(icol, 13.0, color))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .font_family(ty.mono_family)
                                    .text_color(c.text)
                                    .child(SharedString::from(test.command.clone())),
                            )
                            .when(!meta.is_empty(), |d| {
                                d.child(div().flex_none().text_color(color).child(meta))
                            })
                    })),
            );
        }

        if !s.pending.is_empty() {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(s.pending.iter().map(|p| {
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(ty.ui_size_sm))
                            .child(icon(Icon::Dots, 13.0, c.outline))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_color(c.muted)
                                    .child(SharedString::from(p.clone())),
                            )
                    })),
            );
        }

        let images: Vec<PathBuf> = s
            .images
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.is_file() && crate::composer::is_image_path(p))
            .collect();
        if !images.is_empty() {
            let thumbs: Vec<AnyElement> = images
                .iter()
                .map(|p| {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let open = p.clone();
                    let thumb = self.shot_thumb(p, window, cx);
                    let id2 = crate::row_view::row_id(key).wrapping_add(
                        name.bytes().fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize)),
                    );
                    div()
                        .id(("summary-shot", id2))
                        .w(px(120.0))
                        .h(px(84.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .cursor_pointer()
                        .tooltip(Tooltip::text(&t, p.display().to_string()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.pending_image = Some(open.clone());
                            cx.notify();
                        }))
                        .child(
                            div()
                                .w_full()
                                .h(px(66.0))
                                .rounded(px(Radius::SM))
                                .overflow_hidden()
                                .bg(c.surface_2)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(match &thumb {
                                    Some(ready) => img(ready.clone())
                                        .size_full()
                                        .object_fit(ObjectFit::Contain)
                                        .into_any_element(),
                                    None => icon(Icon::Files, 16.0, c.muted).into_any_element(),
                                }),
                        )
                        .into_any_element()
                })
                .collect();
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(6.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(6.0))
                    .children(thumbs),
            );
        }

        card.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use chat_core::turn_summary::{CommandRun, FileChange, TestRun, TurnSummary};

    #[test]
    fn a_summary_with_failures_reports_them() {
        let s = TurnSummary {
            files: vec![FileChange {
                path: "src/a.rs".into(),
                adds: Some(3),
                dels: Some(1),
            }],
            commands: vec![CommandRun {
                command: "cargo build".into(),
                ok: false,
                exit: Some(1),
                duration_ms: None,
            }],
            tests: vec![TestRun {
                command: "cargo test".into(),
                ok: false,
                passed: Some(4),
                failed: Some(1),
            }],
            pending: vec!["clippy".into()],
            images: Vec::new(),
        };
        assert!(s.has_failure());
        assert_eq!(s.files.len(), 1);
    }
}
