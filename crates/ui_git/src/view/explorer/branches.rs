//! The branch explorer: the branch list with filter, the actions of a branch and the two forms
//! that create one.
//!
//! Moved out of `explorer.rs`.

use std::time::SystemTime;

use git_svc::Branch;
use gpui::{AnyElement, FontWeight, Window, div, prelude::*, px};
use theme::Radius;
use ui_kit::{GhostButton, Icon, Pill, Spinner, VirtualList};

use crate::data::GitData;
use crate::fmt::{truncate_end, unix_secs};
use crate::model::Fetch;
use crate::widgets::empty_state;

use super::graph::{icon_action, muted_text};
use super::{GitPanel, ROW_H, branch_row};

impl GitPanel {
    // ----- branches ------------------------------------------------------------------------

    pub(in crate::view) fn branches_view(
        &mut self,
        data: &GitData,
        window: &Window,
        cx: &mut gpui::Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        self.model.update(cx, |m, cx| m.ensure_branches(cx));
        if self.cmp_pick.is_some() {
            return self.cmp_picker_view(window, cx);
        }
        if let Some(c) = self.model.read(cx).branches().compare.clone() {
            return self.compare_view(&c, cx);
        }
        let current = data.status.branch.clone();
        let (fetch, list, selected) = {
            let b = self.model.read(cx).branches();
            (b.fetch.clone(), b.list.clone(), b.selected.clone())
        };
        let this = cx.entity();
        let this_cmp = cx.entity();
        let m_reload = self.model.clone();
        let toolbar = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(div().flex_1().min_w_0().child(self.input_box(
                &self.branch_filter,
                false,
                window,
                cx,
            )))
            .child(
                Pill::compact("git-branch-cmp-open", &theme)
                    .label("Comparar…")
                    .icon(Icon::GitBranch)
                    .tooltip("Comparar dos ramas, tags o commits")
                    .on_click(move |_, _, cx| {
                        this_cmp.update(cx, |p, cx| p.open_compare_picker(cx))
                    }),
            )
            .child(
                Pill::compact("git-branch-new", &theme)
                    .icon(Icon::Plus)
                    .label("Nueva")
                    .active(self.branch_new_open)
                    .tooltip("Crear una rama desde HEAD")
                    .on_click({
                        move |_, _, cx| {
                            this.update(cx, |p, cx| {
                                p.branch_new_open = !p.branch_new_open;
                                cx.notify();
                            })
                        }
                    }),
            )
            .child(icon_action(
                "git-branch-reload",
                &theme,
                Icon::Update,
                "Actualizar",
                move |_, _, cx| m_reload.update(cx, |m, cx| m.reload_branches(cx)),
            ));
        let mut col = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(toolbar);
        if self.branch_new_open {
            col = col.child(self.new_branch_form(cx));
        }
        let filter = self.branch_filter.read(cx).text().trim().to_lowercase();
        let shown: Vec<Branch> = list
            .iter()
            .filter(|b| filter.is_empty() || b.name.to_lowercase().contains(&filter))
            .cloned()
            .collect();
        match fetch {
            Fetch::Failed(e) => {
                return col
                    .child(empty_state(&theme, "No se pudieron leer las ramas", &e))
                    .into_any_element();
            }
            Fetch::NotLoaded | Fetch::Loading if list.is_empty() => {
                return col
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Spinner::new(theme.colors.accent)),
                    )
                    .into_any_element();
            }
            _ => {}
        }
        if let Some(name) = &selected
            && let Some(b) = list.iter().find(|b| &b.name == name)
        {
            col = col.child(self.branch_actions(b, current.as_deref(), cx));
        }
        if shown.is_empty() {
            return col
                .child(empty_state(&theme, "Sin ramas", "Ninguna rama coincide."))
                .into_any_element();
        }
        let now = unix_secs(SystemTime::now());
        let model = self.model.clone();
        let t = theme;
        let budget = (((self.width() - 70.0) / 6.6) as usize).clamp(14, 100);
        let sel = selected.clone();
        let menus = self.row_menus.clone();
        let rows = VirtualList::new("git-branches", shown.len(), ROW_H, move |range, _, _| {
            range
                .filter_map(|i| shown.get(i))
                .map(|b| {
                    branch_row(
                        &t,
                        b,
                        sel.as_deref() == Some(b.name.as_str()),
                        budget,
                        now,
                        &model,
                        &menus,
                    )
                })
                .collect()
        })
        .theme(&theme)
        .w_full()
        .flex_1()
        .min_h_0()
        .track_scroll(self.branches_scroll.clone())
        .has_more(false)
        .end_label("");
        col.child(rows).into_any_element()
    }

    fn new_branch_form(&mut self, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let name = self.new_branch.read(cx).text().trim().to_string();
        let problem = if name.is_empty() {
            None
        } else {
            git_svc::valid_branch_name(&name).err()
        };
        let ready = !name.is_empty() && problem.is_none();
        let model = self.model.clone();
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
                    .child(self.input_box_plain(&self.new_branch, cx)),
            )
            .when_some(problem, |d, p| d.child(muted_text(&theme, p)))
            .child(
                ui_kit::Button::tonal(
                    "git-branch-create",
                    &theme,
                    format!("Crear {} desde HEAD", truncate_end(&name, 24)),
                )
                .disabled(!ready)
                .on_click(move |_, _, cx| {
                    model.update(cx, |m, cx| m.create_branch(&name, None, cx));
                    this.update(cx, |p, cx| {
                        p.branch_new_open = false;
                        cx.notify();
                    });
                }),
            )
            .into_any_element()
    }

    fn branch_actions(
        &mut self,
        b: &Branch,
        current: Option<&str>,
        cx: &mut gpui::Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let busy = self.model.read(cx).gate().is_busy();
        let (m1, m2, m3) = (self.model.clone(), self.model.clone(), self.model.clone());
        let (b1, name2, name3) = (b.clone(), b.name.clone(), b.name.clone());
        let base = current.unwrap_or("HEAD").to_string();
        let same = current == Some(b.name.as_str());
        let mode = self.compare_mode;
        div()
            .flex_none()
            .w_full()
            .p(px(6.0))
            .rounded(px(Radius::CONTROL))
            .bg(theme.colors.surface_2)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .px(px(4.0))
                    .text_size(px(theme.typography.ui_size_sm))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.text)
                    .child(truncate_end(&b.name, 48)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(2.0))
                    .child(
                        GhostButton::new("git-branch-switch", &theme, "Cambiar")
                            .disabled(b.current || busy)
                            .tooltip("git switch (pide confirmación)")
                            .on_click(move |_, _, cx| {
                                m1.update(cx, |m, cx| m.switch_to_branch(&b1, cx))
                            }),
                    )
                    .child(
                        GhostButton::new(
                            "git-branch-cmp",
                            &theme,
                            format!("Comparar con {}", truncate_end(&base, 18)),
                        )
                        .disabled(same)
                        .on_click(move |_, _, cx| {
                            m2.update(cx, |m, cx| m.compare(&base, Some(&name2), mode, cx))
                        }),
                    )
                    .child(
                        GhostButton::new(
                            "git-branch-wt",
                            &theme,
                            "Comparar con el árbol de trabajo",
                        )
                        .on_click(move |_, _, cx| {
                            m3.update(cx, |m, cx| m.compare(&name3, None, mode, cx))
                        }),
                    ),
            )
            .into_any_element()
    }
}
