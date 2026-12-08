//! The history browser of the explorer: the commit list with its graph, search, the detail of a
//! commit and its actions.
//!
//! Moved out of `explorer.rs`.

use std::time::SystemTime;

use git_svc::CommitDetail;
use gpui::{
    AnyElement, ClipboardItem, Entity, FontWeight, SharedString, Window, div, prelude::*, px,
};
use theme::Radius;
use ui_kit::{ContextMenu, GhostButton, Icon, MenuItem, Pill, ScrollArea, Spinner, VirtualList};

use crate::data::DiffTarget;
use crate::graph;
use crate::fmt::{plural, relative_time, truncate_end, unix_secs};
use crate::model::{CommitState, Fetch};
use crate::widgets::{diff_card, empty_state, file_row, hover_only};

use super::graph::{file_rows_of, icon_action, muted_text, ref_pill, short};
use super::{COL_W, FILES_LIMIT, GitPanel, ROW_H, commit_file_menu_items, commit_row, open_spec};

impl GitPanel {
    // ----- history -------------------------------------------------------------------------

    pub(in crate::view) fn history_view(
        &mut self,
        window: &Window,
        cx: &mut gpui::Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        self.model.update(cx, |m, cx| m.ensure_history(cx));
        let (all_refs, fetch, selected) = {
            let h = self.model.read(cx).history();
            (h.all_refs, h.fetch.clone(), h.selected.is_some())
        };
        let model = self.model.clone();
        let m2 = self.model.clone();
        let this_cmp = cx.entity();
        let toolbar = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(div().flex_1().min_w_0().child(self.input_box(
                &self.hist_search,
                false,
                window,
                cx,
            )))
            .child(
                Pill::compact("git-hist-all", &theme)
                    .label("Todas")
                    .tooltip("Mostrar todas las ramas y etiquetas")
                    .active(all_refs)
                    .on_click(move |_, _, cx| {
                        model.update(cx, |m, cx| {
                            let all = !m.history().all_refs;
                            m.set_history_all(all, cx)
                        })
                    }),
            )
            .child(
                Pill::compact("git-hist-cmp", &theme)
                    .label("Comparar…")
                    .icon(Icon::GitBranch)
                    .tooltip("Comparar dos ramas, tags o commits")
                    .on_click(move |_, _, cx| {
                        this_cmp.update(cx, |p, cx| p.open_compare_picker(cx))
                    }),
            )
            .child(icon_action(
                "git-hist-reload",
                &theme,
                Icon::Update,
                "Actualizar",
                move |_, _, cx| m2.update(cx, |m, cx| m.reload_history(cx)),
            ));
        let hint = div()
            .flex_none()
            .px(px(4.0))
            .text_size(px(theme.typography.ui_size_xs))
            .text_color(theme.colors.muted)
            .child("Busca por mensaje, @autor o ruta:archivo");

        let content: AnyElement = match &fetch {
            Fetch::Failed(e) => empty_state(&theme, "No se pudo leer el historial", e),
            Fetch::NotLoaded | Fetch::Loading
                if self.model.read(cx).history().entries.is_empty() =>
            {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Spinner::new(theme.colors.accent))
                    .into_any_element()
            }
            _ if self.split() => {
                let list = self.commit_list(cx);
                let detail = self.commit_detail_view(false, cx);
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(list),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(detail),
                    )
                    .into_any_element()
            }
            _ if selected => self.commit_detail_view(true, cx),
            _ => self.commit_list(cx),
        };
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(toolbar)
            .child(hint)
            .child(content)
            .into_any_element()
    }

    fn commit_list(&mut self, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let (entries, graph, has_more, loading_more, selected, marked) = {
            let h = self.model.read(cx).history();
            (
                h.entries.clone(),
                h.graph.clone(),
                h.has_more,
                h.loading_more,
                h.selected.as_ref().map(|s| s.hash.clone()),
                h.marked.clone(),
            )
        };
        if entries.is_empty() {
            return empty_state(
                &theme,
                "Sin resultados",
                "Ningún commit coincide con la búsqueda.",
            );
        }
        let cols = if graph.is_empty() {
            0
        } else {
            graph::columns(&graph)
        };
        let width = self.width() * if self.split() { 0.5 } else { 1.0 };
        let budget = (((width - 40.0 - cols as f32 * COL_W) / 6.6) as usize).clamp(12, 90);
        let now = unix_secs(SystemTime::now());
        let model = self.model.clone();
        let more = self.model.clone();
        let t = theme;
        let menus = self.row_menus.clone();
        let picked = marked.clone();
        let list = VirtualList::new("git-commits", entries.len(), ROW_H, move |range, _, _| {
            range
                .filter_map(|i| entries.get(i).map(|e| (i, e)))
                .map(|(i, e)| {
                    let is_sel = selected.as_deref() == Some(e.hash.as_str());
                    let is_marked = picked.iter().any(|h| h == &e.hash);
                    let g = graph.get(i).cloned();
                    commit_row(
                        &t, e, g, cols, is_sel, is_marked, budget, now, &model, &menus,
                    )
                })
                .collect()
        })
        .theme(&theme)
        .w_full()
        .flex_1()
        .min_h_0()
        .track_scroll(self.history_scroll.clone())
        .has_more(has_more)
        .loading_more(loading_more)
        .end_label("Fin del historial")
        .on_end_reached(move |_, cx| more.update(cx, |m, cx| m.history_more(cx)));
        if marked.len() < 2 {
            return list.into_any_element();
        }
        // Ctrl+clic marked two commits: offer the comparison and a way to clear the marks.
        let m_cmp = self.model.clone();
        let m_clear = self.model.clone();
        let bar = div()
            .flex_none()
            .w_full()
            .px(px(6.0))
            .py(px(4.0))
            .rounded(px(Radius::CONTROL))
            .bg(theme.colors.surface_2)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(theme.colors.muted)
                    .child(format!(
                        "2 commits seleccionados: {} y {}",
                        short(&marked[0]),
                        short(&marked[1])
                    )),
            )
            .child(
                GhostButton::new("git-cmp-marked", &theme, "Comparar seleccionados")
                    .on_click(move |_, _, cx| m_cmp.update(cx, |m, cx| m.compare_marked(cx))),
            )
            .child(
                GhostButton::new("git-cmp-marked-clear", &theme, "Quitar").on_click(
                    move |_, _, cx| {
                        m_clear.update(cx, |m, cx| m.clear_marked(cx));
                    },
                ),
            );
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(bar)
            .child(list)
            .into_any_element()
    }

    fn commit_detail_view(&mut self, back: bool, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let Some(sel) = self.model.read(cx).history().selected.clone() else {
            return empty_state(
                &theme,
                "Elige un commit",
                "Verás su mensaje, sus archivos y el diff de cada uno.",
            );
        };
        let this = cx.entity();
        let detail_scroll = self.scroll_handle("git-commit-detail");
        let mut col = ScrollArea::new("git-commit-detail", &theme)
            .flex_1()
            .min_h_0()
            .w_full()
            .track_scroll(detail_scroll)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .pb(px(8.0));
        if back {
            let model = self.model.clone();
            col = col.child(
                div().flex_none().flex().flex_row().child(
                    GhostButton::new("git-commit-back", &theme, "‹ Historial")
                        .on_click(move |_, _, cx| model.update(cx, |m, cx| m.close_commit(cx))),
                ),
            );
        }
        let detail = match &sel.state {
            CommitState::Loading => {
                return col
                    .child(muted_text(&theme, "Cargando commit…"))
                    .into_any_element();
            }
            CommitState::Failed(e) => {
                return col
                    .child(muted_text(
                        &theme,
                        format!("No se pudo leer el commit: {e}"),
                    ))
                    .into_any_element();
            }
            CommitState::Ready(d) => d.clone(),
        };
        let e = &detail.entry;
        let now = unix_secs(SystemTime::now());
        col = col
            .child(
                div()
                    .px(px(4.0))
                    .text_size(px(theme.typography.ui_size_lg))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text)
                    .child(e.subject.clone()),
            )
            .child(
                div()
                    .px(px(4.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .text_size(px(theme.typography.ui_size_sm))
                    .text_color(c.muted)
                    .child(format!("{} <{}>", e.author, e.email))
                    .child(format!(
                        "{} · hace {}",
                        detail.author_date,
                        relative_time(e.timestamp, now)
                    ))
                    .when(detail.committer != e.author, |d| {
                        d.child(format!("Confirmado por {}", detail.committer))
                    }),
            );
        // Hash, parents and refs.
        let mut chips: Vec<AnyElement> = vec![
            div()
                .font_family(theme.typography.mono_family)
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(c.muted)
                .child(short(&e.hash))
                .into_any_element(),
        ];
        chips.extend(e.refs.iter().map(|r| ref_pill(&theme, r, None)));
        col = col.child(
            div()
                .px(px(4.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .children(chips),
        );
        if !e.parents.is_empty() {
            let mut parents: Vec<AnyElement> = vec![
                div()
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child(if e.parents.len() > 1 {
                        "Padres"
                    } else {
                        "Padre"
                    })
                    .into_any_element(),
            ];
            for p in &e.parents {
                let model = self.model.clone();
                let hash = p.clone();
                parents.push(
                    GhostButton::new(
                        SharedString::from(format!("git-parent-{p}")),
                        &theme,
                        short(p),
                    )
                    .tooltip("Ir al commit padre")
                    .on_click(move |_, _, cx| model.update(cx, |m, cx| m.select_commit(&hash, cx)))
                    .into_any_element(),
                );
            }
            col = col.child(
                div()
                    .px(px(4.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.0))
                    .children(parents),
            );
        }
        col = col.child(self.commit_actions(&detail, &this, cx));
        if self.commit_branch_open {
            col = col.child(self.commit_branch_form(&detail, cx));
        }
        if !detail.body.is_empty() {
            col = col.child(
                div()
                    .w_full()
                    .p(px(8.0))
                    .rounded(px(Radius::CONTROL))
                    .bg(c.surface_0)
                    .flex()
                    .flex_col()
                    .text_size(px(theme.typography.ui_size_sm))
                    .text_color(c.text)
                    .children(detail.body.lines().map(|l| {
                        if l.trim().is_empty() {
                            div().h(px(6.0)).into_any_element()
                        } else {
                            div().child(l.to_string()).into_any_element()
                        }
                    })),
            );
        }
        col.child(self.commit_files(&detail, cx)).into_any_element()
    }

    fn commit_actions(
        &mut self,
        d: &CommitDetail,
        this: &Entity<GitPanel>,
        cx: &mut gpui::Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let hash = d.entry.hash.clone();
        let (h1, h2, h3) = (hash.clone(), hash.clone(), hash.clone());
        let (h4, h5, h6) = (hash.clone(), hash.clone(), hash);
        let summary = d.entry.subject.clone();
        let (m2, m3) = (self.model.clone(), self.model.clone());
        let (m4, m5, m6) = (self.model.clone(), self.model.clone(), self.model.clone());
        let this = this.clone();
        let busy = self.model.read(cx).gate().is_busy();
        div()
            .flex_none()
            .px(px(2.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(2.0))
            .child(
                GhostButton::new("git-commit-copy", &theme, "Copiar hash")
                    .icon(Icon::Copy)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(h1.clone()))
                    }),
            )
            .child(
                GhostButton::new("git-commit-review", &theme, "Diff completo")
                    .icon(Icon::Review)
                    .tooltip("Abrir todos los cambios en una pestaña de revisión")
                    .on_click(move |_, _, cx| m2.update(cx, |m, cx| m.open_commit_review(&h2, cx))),
            )
            .child(
                GhostButton::new("git-commit-checkout", &theme, "Ir a este commit")
                    .disabled(busy)
                    .tooltip("git checkout: deja HEAD separado (pide confirmación)")
                    .on_click(move |_, _, cx| m3.update(cx, |m, cx| m.checkout_commit(&h3, cx))),
            )
            .child(
                GhostButton::new("git-commit-branch", &theme, "Crear rama aquí")
                    .icon(Icon::GitBranch)
                    .disabled(busy)
                    .on_click(move |_, _, cx| {
                        this.update(cx, |p, cx| {
                            p.commit_branch_open = !p.commit_branch_open;
                            cx.notify();
                        })
                    }),
            )
            .child(
                GhostButton::new("git-commit-explain", &theme, "Explicar")
                    .icon(Icon::Agents)
                    .tooltip("Enviar el commit a un agente para que lo explique")
                    .on_click(move |_, _, cx| {
                        m4.update(cx, |m, cx| m.explain_commit(&h4, cx));
                    }),
            )
            .child(
                GhostButton::new("git-commit-agent-review", &theme, "Revisar")
                    .icon(Icon::Review)
                    .tooltip("Pedir a un agente que revise este commit")
                    .on_click(move |_, _, cx| {
                        m5.update(cx, |m, cx| m.review_commit(&h5, cx));
                    }),
            )
            .child(
                GhostButton::new("git-commit-mention", &theme, "Mencionar")
                    .icon(Icon::Send)
                    .tooltip("Poner el commit en el compositor del chat sin enviarlo")
                    .on_click(move |_, _, cx| {
                        m6.update(cx, |m, cx| m.mention_commit(&h6, &summary, cx));
                    }),
            )
            .into_any_element()
    }

    fn commit_branch_form(&mut self, d: &CommitDetail, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let name = self.commit_branch.read(cx).text().trim().to_string();
        let problem = if name.is_empty() {
            None
        } else {
            git_svc::valid_branch_name(&name).err()
        };
        let ready = !name.is_empty() && problem.is_none();
        let model = self.model.clone();
        let hash = d.entry.hash.clone();
        let this = cx.entity();
        div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .w_full()
                    .child(self.input_box_plain(&self.commit_branch, cx)),
            )
            .when_some(problem, |d, p| d.child(muted_text(&theme, p)))
            .child(
                div().flex().flex_row().gap(px(4.0)).child(
                    ui_kit::Button::tonal(
                        "git-commit-branch-go",
                        &theme,
                        format!("Crear {} aquí", truncate_end(&name, 24)),
                    )
                    .disabled(!ready)
                    .on_click(move |_, _, cx| {
                        model.update(cx, |m, cx| m.create_branch(&name, Some(&hash), cx));
                        this.update(cx, |p, cx| {
                            p.commit_branch_open = false;
                            cx.notify();
                        });
                    }),
                ),
            )
            .into_any_element()
    }

    fn commit_files(&mut self, d: &CommitDetail, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let hash = d.entry.hash.clone();
        let (a, r) = d.totals();
        let diff = self.model.read(cx).diff().cloned();
        let compact = self.is_compact();
        let budget = crate::view::path_budget(
            self.width() * if self.split() { 0.5 } else { 1.0 } - 40.0,
            compact,
        );
        let limit = if self.show_all_files {
            d.files.len()
        } else {
            FILES_LIMIT
        };
        let rows = file_rows_of(&d.files, limit);
        let mut out: Vec<AnyElement> = Vec::new();
        out.push(
            div()
                .flex_none()
                .px(px(4.0))
                .pt(px(4.0))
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
                        .text_color(theme.colors.muted)
                        .child(plural(d.files.len(), "archivo", "archivos")),
                )
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(theme.typography.mono_family)
                        .text_size(px(theme.typography.ui_size_xs))
                        .flex()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_color(theme.colors.success)
                                .child(format!("+{a}")),
                        )
                        .child(div().text_color(theme.colors.error).child(format!("−{r}"))),
                )
                .into_any_element(),
        );
        if d.files.is_empty() {
            out.push(
                muted_text(&theme, "Commit sin archivos (vacío o solo fusión)").into_any_element(),
            );
        }
        for (f, row) in d.files.iter().zip(rows) {
            let target = DiffTarget::commit(&hash, f);
            let selected = diff.as_ref().is_some_and(|x| x.target == target);
            let (m1, t1) = (self.model.clone(), target.clone());
            let (m2, t2) = (self.model.clone(), target.clone());
            let open = icon_action(
                SharedString::from(format!("cf-open-{}", row.text)),
                &theme,
                Icon::ArrowUpRight,
                "Abrir el archivo en esta versión",
                move |_, _, cx| {
                    let (path, rev) = open_spec(&t2);
                    if let Some(rev) = rev {
                        m2.update(cx, |m, cx| m.open_file_at(rev, path, None, cx));
                    }
                },
            )
            .into_any_element();
            let rowmenu = self.row_menus.get(format!("cf-{hash}-{}", row.text));
            let mut menu_items = commit_file_menu_items(&self.model, &target, &row.path);
            menu_items.push(MenuItem::separator());
            menu_items.extend(self.gitignore_items(&row.path, cx));
            let open = div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .child(open)
                .child(hover_only(
                    rowmenu.more_button(format!("cf-{hash}-{}", row.text), &theme),
                    "git-file-row",
                ))
                .into_any_element();
            let ctx_id = SharedString::from(format!("git-cf-ctx-{hash}-{}", row.text));
            let row_el = file_row(
                &theme,
                SharedString::from(format!("cf-{}", row.text)),
                &row,
                selected,
                compact,
                budget,
                move |_, _, cx| m1.update(cx, |m, cx| m.toggle_diff(t1.clone(), cx)),
                Some(open),
                None,
            );
            out.push(
                ContextMenu::new(ctx_id, &theme)
                    .handle(rowmenu.handle())
                    .fill(true)
                    .items(menu_items)
                    .target(row_el)
                    .into_any_element(),
            );
            if selected && let Some(slot) = &diff {
                out.push(diff_card(&theme, slot, compact, &self.model));
            }
        }
        if d.files.len() > limit {
            let this = cx.entity();
            out.push(
                div()
                    .pl(px(6.0))
                    .flex_none()
                    .child(
                        GhostButton::new(
                            "git-commit-all-files",
                            &theme,
                            format!("Mostrar los {} archivos", d.files.len()),
                        )
                        .on_click(move |_, _, cx| {
                            this.update(cx, |p, cx| {
                                p.show_all_files = true;
                                cx.notify();
                            })
                        }),
                    )
                    .into_any_element(),
            );
        }
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .children(out)
            .into_any_element()
    }
}
