//! The comparison views of the explorer: the reference picker, the mode / swap bar and the
//! bodies of a comparison, with its file rows and the commits unique to each side.
//!
//! Moved out of `explorer.rs`.

use std::time::SystemTime;

use git_svc::{CompareMode, Comparison, LogEntry};
use gpui::{
    AnyElement, ClickEvent, Entity, FontWeight, SharedString, Window, div, prelude::*, px,
};
use theme::Radius;
use ui_kit::{GhostButton, Icon, Pill, ScrollArea, TextField, Tooltip};

use crate::data::DiffTarget;
use crate::fmt::{plural, relative_time, truncate_end, unix_secs};
use crate::model::{CompareState, CompareView};
use crate::widgets::{diff_card, empty_state, file_row};

use super::graph::{file_rows_of, icon_action, muted_text, short};
use super::{COMPARE_ROWS, FILES_LIMIT, GitPanel, Tab, WORKTREE, open_spec};

/// One reference offered by the "Comparar…" picker.
struct CmpCandidate {
    /// What the row shows.
    label: String,
    /// What goes into the field (a revision, or [`WORKTREE`]).
    rev: String,
    hint: &'static str,
}

impl GitPanel {
    /// The reference picker: A is the base, B what is compared (or the working tree).
    pub(super) fn cmp_picker_view(&mut self, window: &Window, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let Some(pick) = self.cmp_pick else {
            return empty_state(&theme, "Comparar", "");
        };
        let a = self.cmp_a.read(cx).text().to_string();
        let b = self.cmp_b.read(cx).text().to_string();
        let active = if pick.side_a { a.clone() } else { b.clone() };
        let filter = active.trim().to_lowercase();
        let mut cands = self.compare_candidates(cx);
        if !filter.is_empty() {
            cands.retain(|x| {
                x.label.to_lowercase().contains(&filter) || x.rev.to_lowercase().contains(&filter)
            });
        }
        let ready = !a.trim().is_empty() && !b.trim().is_empty();
        let this = cx.entity();
        let t_swap = cx.entity();
        let t_a = cx.entity();
        let t_b = cx.entity();
        let t_run = cx.entity();
        let t_cancel = cx.entity();
        let (fa, fb) = (self.cmp_a.clone(), self.cmp_b.clone());
        let swap = {
            let (fa, fb) = (fa.clone(), fb.clone());
            move |_: &ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                let ta = fa.read(cx).text().to_string();
                let tb = fb.read(cx).text().to_string();
                fa.update(cx, |f, cx| f.set_text(&tb, cx));
                fb.update(cx, |f, cx| f.set_text(&ta, cx));
                t_swap.update(cx, |p, cx| {
                    if let Some(p) = p.cmp_pick.as_mut() {
                        p.side_a = true;
                    }
                    cx.notify();
                });
            }
        };
        let mut col = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .px(px(4.0))
                    .text_size(px(theme.typography.ui_size_lg))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text)
                    .child("Comparar dos referencias"),
            )
            .child(
                div()
                    .px(px(4.0))
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child("A es la base. B es lo que se compara (una rama, un tag, un commit o el árbol de trabajo)."),
            );
        let field = |label: &'static str,
                     field: &Entity<TextField>,
                     side_a: bool,
                     this: &Entity<GitPanel>| {
            let theme = self.ctx.theme;
            let t = this.clone();
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div().flex().flex_row().items_center().gap(px(4.0)).child(
                        Pill::compact(SharedString::from(format!("git-cmp-side-{label}")), &theme)
                            .label(label)
                            .active(if side_a { pick.side_a } else { !pick.side_a })
                            .tooltip("Las sugerencias rellenan este lado")
                            .on_click(move |_, _, cx| {
                                t.update(cx, |p, cx| {
                                    if let Some(p) = p.cmp_pick.as_mut() {
                                        p.side_a = side_a;
                                    }
                                    cx.notify();
                                })
                            }),
                    ),
                )
                .child(
                    div()
                        .w_full()
                        .child(self.input_box(field, false, window, cx)),
                )
        };
        col = col.child(
            div()
                .flex_none()
                .w_full()
                .flex()
                .flex_row()
                .items_end()
                .gap(px(6.0))
                .child(field("A", &self.cmp_a, true, &t_a))
                .child(
                    GhostButton::new("git-cmp-pick-swap", &theme, "⇄")
                        .tooltip("Invertir A y B")
                        .on_click(swap),
                )
                .child(field("B", &self.cmp_b, false, &t_b)),
        );
        col = col.child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    ui_kit::Button::tonal("git-cmp-pick-run", &theme, "Comparar")
                        .disabled(!ready)
                        .on_click(move |_, _, cx| t_run.update(cx, |p, cx| p.run_compare_pick(cx))),
                )
                .child(
                    GhostButton::new("git-cmp-pick-cancel", &theme, "Cancelar").on_click(
                        move |_, _, cx| {
                            t_cancel.update(cx, |p, cx| {
                                p.cmp_pick = None;
                                cx.notify();
                            })
                        },
                    ),
                )
                .child(
                    div()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(if pick.side_a {
                            "Sugerencias para A"
                        } else {
                            "Sugerencias para B"
                        }),
                ),
        );
        let mut list = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(1.0));
        if cands.is_empty() {
            list = list.child(muted_text(&theme, "Ninguna referencia coincide."));
        }
        let side_a = pick.side_a;
        let row_bg = c.surface_2;
        for (i, cand) in cands.iter().take(40).enumerate() {
            let row_model = this.clone();
            let fa = fa.clone();
            let fb = fb.clone();
            let rev = cand.rev.clone();
            let label = cand.label.clone();
            let hint = cand.hint;
            list = list.child(
                div()
                    .id(SharedString::from(format!("git-cmp-cand-{i}")))
                    .w_full()
                    .px(px(8.0))
                    .py(px(5.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(Radius::CONTROL))
                    .cursor_pointer()
                    .hover(move |s| s.bg(row_bg))
                    .on_click(move |_, _, cx| {
                        let field = if side_a { &fa } else { &fb };
                        field.update(cx, |f, cx| f.set_text(&rev, cx));
                        row_model.update(cx, |p, cx| {
                            if let Some(p) = p.cmp_pick.as_mut() {
                                p.side_a = !side_a;
                            }
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_md))
                            .text_color(theme.colors.text)
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(theme.colors.muted)
                            .child(hint),
                    ),
            );
        }
        let scroll = self.scroll_handle("git-cmp-pick");
        col = col.child(
            ScrollArea::new("git-cmp-pick", &theme)
                .flex_1()
                .min_h_0()
                .w_full()
                .track_scroll(scroll)
                .child(list),
        );
        col.into_any_element()
    }

    /// References the picker offers: HEAD, the working tree, branches, tags and recent commits.
    fn compare_candidates(&self, cx: &gpui::App) -> Vec<CmpCandidate> {
        let m = self.model.read(cx);
        let mut out = vec![
            CmpCandidate {
                label: "HEAD".into(),
                rev: "HEAD".into(),
                hint: "punta actual",
            },
            CmpCandidate {
                label: WORKTREE.into(),
                rev: WORKTREE.into(),
                hint: "cambios sin commitear",
            },
        ];
        for b in m.branches().list.iter() {
            out.push(CmpCandidate {
                label: b.name.clone(),
                rev: b.name.clone(),
                hint: if b.remote { "rama remota" } else { "rama" },
            });
        }
        for t in m.branches().tags.iter() {
            out.push(CmpCandidate {
                label: t.name.clone(),
                rev: t.name.clone(),
                hint: "tag",
            });
        }
        for e in m.history().entries.iter().take(40) {
            out.push(CmpCandidate {
                label: format!("{} {}", e.short_hash, truncate_end(&e.subject, 48)),
                rev: e.hash.clone(),
                hint: "commit reciente",
            });
        }
        let mut seen = std::collections::HashSet::new();
        out.retain(|c| seen.insert(c.rev.clone()));
        out
    }

    pub(super) fn compare_view(&mut self, c: &CompareView, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let col_ = theme.colors;
        let compare_scroll = self.scroll_handle("git-compare");
        let mut col = ScrollArea::new("git-compare", &theme)
            .flex_1()
            .min_h_0()
            .w_full()
            .track_scroll(compare_scroll)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .pb(px(8.0));
        let model = self.model.clone();
        col = col.child(
            div().flex_none().flex().flex_row().child(
                GhostButton::new("git-compare-back", &theme, "‹ Ramas")
                    .on_click(move |_, _, cx| model.update(cx, |m, cx| m.close_compare(cx))),
            ),
        );
        let target_label = c
            .target
            .clone()
            .unwrap_or_else(|| "árbol de trabajo".into());
        col = col.child(
            div()
                .px(px(4.0))
                .text_size(px(theme.typography.ui_size_lg))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(col_.text)
                .child(format!(
                    "{} ↔ {}",
                    truncate_end(&c.base, 30),
                    truncate_end(&target_label, 30)
                )),
        );
        // Mode, swap, open in review.
        let (mm, ms, mr) = (self.model.clone(), self.model.clone(), self.model.clone());
        let (mm2, mode) = (self.model.clone(), c.mode);
        let has_target = c.target.is_some();
        col = col.child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(4.0))
                .child(
                    Pill::compact("git-cmp-mb", &theme)
                        .label("Cambios de la rama")
                        .tooltip("Lo que la rama cambió desde que salió de la otra (como un pull request)")
                        .active(mode == CompareMode::MergeBase)
                        .on_click(move |_, _, cx| {
                            mm.update(cx, |m, cx| m.set_compare_mode(CompareMode::MergeBase, cx))
                        }),
                )
                .child(
                    Pill::compact("git-cmp-direct", &theme)
                        .label("Diferencia directa")
                        .tooltip("Las dos puntas tal como están")
                        .active(mode == CompareMode::Direct)
                        .on_click(move |_, _, cx| {
                            mm2.update(cx, |m, cx| m.set_compare_mode(CompareMode::Direct, cx))
                        }),
                )
                .when(has_target, |d| {
                    d.child(
                        GhostButton::new("git-cmp-swap", &theme, "Invertir")
                            .on_click(move |_, _, cx| ms.update(cx, |m, cx| m.swap_compare(cx))),
                    )
                })
                .child(
                    GhostButton::new("git-cmp-review", &theme, "Abrir en revisión")
                        .icon(Icon::Review)
                        .on_click(move |_, _, cx| {
                            mr.update(cx, |m, cx| m.open_compare_review(cx))
                        }),
                ),
        );
        match &c.state {
            CompareState::Loading => col
                .child(muted_text(&theme, "Comparando…"))
                .into_any_element(),
            CompareState::Failed(e) => col
                .child(muted_text(&theme, format!("No se pudo comparar: {e}")))
                .into_any_element(),
            CompareState::Ready(cmp) => {
                let cmp = cmp.clone();
                col.child(self.compare_body(&cmp, cx)).into_any_element()
            }
        }
    }

    fn compare_body(&mut self, cmp: &Comparison, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let (a, r) = cmp.totals();
        let diff = self.model.read(cx).diff().cloned();
        let compact = self.is_compact();
        let budget = crate::view::path_budget(self.width() - 40.0, compact);
        let mut out: Vec<AnyElement> = Vec::new();
        let ahead_label = cmp.target.as_deref().unwrap_or("el árbol de trabajo");
        let mut summary = format!(
            "{} adelante / {} atrás desde la base común",
            cmp.ahead, cmp.behind
        );
        summary.push_str(&format!(
            " · {ahead_label} sobre {}",
            truncate_end(&cmp.base, 24)
        ));
        out.push(
            div()
                .px(px(4.0))
                .text_size(px(theme.typography.ui_size_sm))
                .text_color(c.muted)
                .child(summary)
                .into_any_element(),
        );
        out.push(
            div()
                .px(px(4.0))
                .pt(px(2.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(theme.typography.ui_size_sm))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.muted)
                        .child(plural(cmp.files_total, "archivo", "archivos")),
                )
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(theme.typography.mono_family)
                        .text_size(px(theme.typography.ui_size_xs))
                        .flex()
                        .gap(px(6.0))
                        .child(div().text_color(c.success).child(format!("+{a}")))
                        .child(div().text_color(c.error).child(format!("−{r}"))),
                )
                .when_some(cmp.merge_base.clone(), |d, mb| {
                    d.child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.muted)
                            .child(format!("base común {}", short(&mb))),
                    )
                })
                .into_any_element(),
        );
        if cmp.files.is_empty() {
            out.push(muted_text(&theme, "Sin diferencias de archivos").into_any_element());
        }
        let rows = file_rows_of(&cmp.files, FILES_LIMIT);
        for (f, row) in cmp.files.iter().zip(rows) {
            let target = DiffTarget::compare(&cmp.base, cmp.target.as_deref(), cmp.mode, f);
            let selected = diff.as_ref().is_some_and(|x| x.target == target);
            let (m1, t1) = (self.model.clone(), target.clone());
            let (m2, t2) = (self.model.clone(), target.clone());
            let open = icon_action(
                SharedString::from(format!("cmpf-open-{}", row.text)),
                &theme,
                Icon::ArrowUpRight,
                "Abrir el archivo",
                move |_, _, cx| {
                    let (path, rev) = open_spec(&t2);
                    match rev {
                        Some(rev) => m2.update(cx, |m, cx| m.open_file_at(rev, path, None, cx)),
                        None => m2.update(cx, |m, cx| m.open_file(&path, None, cx)),
                    }
                },
            )
            .into_any_element();
            out.push(
                file_row(
                    &theme,
                    SharedString::from(format!("cmpf-{}", row.text)),
                    &row,
                    selected,
                    compact,
                    budget,
                    move |_, _, cx| m1.update(cx, |m, cx| m.toggle_diff(t1.clone(), cx)),
                    Some(open),
                    None,
                )
                .into_any_element(),
            );
            if selected && let Some(slot) = &diff {
                out.push(diff_card(&theme, slot, compact, &self.model));
            }
        }
        if cmp.files_total > cmp.files.len() {
            out.push(
                muted_text(
                    &theme,
                    format!(
                        "… y {} archivos más (se listan {})",
                        cmp.files_total - cmp.files.len(),
                        cmp.files.len()
                    ),
                )
                .into_any_element(),
            );
        }
        let target_name = cmp.target.clone().unwrap_or_else(|| "HEAD".into());
        out.extend(self.compare_commit_rows(
            &cmp.commits_b,
            format!(
                "Solo en {} ({} de {})",
                truncate_end(&target_name, 24),
                cmp.commits_b.len(),
                cmp.ahead
            ),
            cx,
        ));
        out.extend(self.compare_commit_rows(
            &cmp.commits_a,
            format!(
                "Solo en {} ({} de {})",
                truncate_end(&cmp.base, 24),
                cmp.commits_a.len(),
                cmp.behind
            ),
            cx,
        ));
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .children(out)
            .into_any_element()
    }

    /// The unique commits of one side of a comparison; `heading` already carries the counts.
    fn compare_commit_rows(
        &mut self,
        entries: &[LogEntry],
        heading: String,
        cx: &mut gpui::Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        if entries.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<AnyElement> = vec![
            div()
                .px(px(4.0))
                .pt(px(8.0))
                .text_size(px(theme.typography.ui_size_sm))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.muted)
                .child(heading)
                .into_any_element(),
        ];
        let now = unix_secs(SystemTime::now());
        for e in entries.iter().take(COMPARE_ROWS) {
            let model = self.model.clone();
            let hash = e.hash.clone();
            let this = cx.entity();
            out.push(
                div()
                    .id(SharedString::from(format!("cmpc-{}", e.short_hash)))
                    .w_full()
                    .h(px(28.0))
                    .flex_none()
                    .px(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(Radius::CONTROL))
                    .cursor_pointer()
                    .hover(move |s| s.bg(c.surface_2))
                    .tooltip(Tooltip::text(&theme, "Ver este commit en el historial"))
                    .on_click(move |_, _, cx| {
                        model.update(cx, |m, cx| m.select_commit(&hash, cx));
                        this.update(cx, |p, cx| p.open_explorer(Tab::History, cx));
                    })
                    .child(
                        div()
                            .flex_none()
                            .font_family(theme.typography.mono_family)
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.muted)
                            .child(e.short_hash.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_md))
                            .text_color(c.text)
                            .child(e.subject.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.muted)
                            .child(relative_time(e.timestamp, now)),
                    )
                    .into_any_element(),
            );
        }
        if entries.len() > COMPARE_ROWS {
            out.push(
                muted_text(&theme, format!("… y {} más", entries.len() - COMPARE_ROWS))
                    .into_any_element(),
            );
        }
        out
    }
}
