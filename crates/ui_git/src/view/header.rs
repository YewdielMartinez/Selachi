//! The header of the git panel (branch, worktrees, sync) and the worktree switcher.
//!
//! Moved out of `view.rs`.

use git_svc::{GitAction, Worktree};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FontWeight, SharedString, Window, div,
    prelude::*, px,
};
use panel_api::Icon;
use theme::Radius;
use ui_kit::{Button, GhostButton, Pill, Placement, Popover, ScrollArea, Tooltip, icon};

use crate::cmd::{GitOp, Slot};
use crate::data::{GitData, same_path, worktree_label};
use crate::fmt::truncate_middle;
use crate::widgets::{gate_card, gitignore_card, mini_button, quiet_error_card, tag};

use super::{GitPanel, Layout, Tab};

impl GitPanel {
    pub(super) fn header(
        &mut self,
        data: Option<&GitData>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.is_compact();
        let Some(data) = data else {
            return div().h(px(28.0)).into_any_element();
        };
        let st = &data.status;
        let branch = match (&st.branch, st.detached) {
            (Some(b), _) => truncate_middle(b, if compact { 22 } else { 36 }),
            (None, true) => format!(
                "HEAD separado {}",
                st.head_oid.as_deref().map_or("", |h| &h[..h.len().min(7)])
            ),
            (None, false) => "sin commits".to_string(),
        };
        let dirty = st.is_dirty() || !st.untracked.is_empty();
        let mut pill = div()
            .h(px(28.0))
            .min_w_0()
            .max_w_full()
            .overflow_hidden()
            .px(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .rounded(px(Radius::PILL))
            .bg(c.surface_2)
            .child(icon(Icon::GitBranch, 16.0, c.muted))
            .child(
                div()
                    .min_w_0()
                    .flex_shrink()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(px(theme.typography.ui_size_md))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child(branch),
            );
        if let (Some(up), false) = (&st.upstream, compact) {
            pill = pill.child(
                div()
                    .min_w_0()
                    .flex_shrink()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(px(theme.typography.ui_size_sm))
                    .text_color(c.muted)
                    .child(truncate_middle(up, 22)),
            );
        }
        if st.ahead > 0 || st.behind > 0 {
            let mut counts = String::new();
            if st.ahead > 0 {
                counts.push_str(&format!("↑{}", st.ahead));
            }
            if st.behind > 0 {
                if !counts.is_empty() {
                    counts.push(' ');
                }
                counts.push_str(&format!("↓{}", st.behind));
            }
            pill = pill.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child(counts),
            );
        }
        if dirty {
            pill = pill.child(
                div()
                    .id("git-dirty")
                    .size(px(7.0))
                    .flex_none()
                    .rounded_full()
                    .bg(c.accent)
                    .tooltip(Tooltip::text(&theme, "Hay cambios sin confirmar")),
            );
        }
        let this = cx.entity();
        let this_branches = this.clone();
        let this_repos = this.clone();
        let in_tabs = self.layout() == Layout::Tabs;
        let wt_name = data
            .worktree_at(
                self.model
                    .read(cx)
                    .root()
                    .unwrap_or(std::path::Path::new("")),
            )
            .map(|w| worktree_label(w).0)
            .unwrap_or_else(|| "worktree".to_string());
        let trigger = Pill::new("git-wt-trigger", &theme)
            .icon(Icon::Folder)
            .when(!compact, |p| p.label(truncate_middle(&wt_name, 22)))
            .active(self.wt_open)
            .tooltip(format!("Worktree: {wt_name}"))
            .child(icon(Icon::ChevronDown, 16.0, c.muted))
            .on_click({
                let this = this.clone();
                let model = self.model.clone();
                move |_, _, cx| {
                    this.update(cx, |p, cx| {
                        p.wt_open = !p.wt_open;
                        if p.wt_open {
                            model.update(cx, |m, cx| m.refresh_worktrees(cx));
                        }
                        cx.notify();
                    });
                }
            });
        let repo_switcher = self.repo_switcher(cx);
        let menu = self.worktree_menu(data, window, cx);
        let popover = Popover::new("git-wt-pop", &theme)
            .open(self.wt_open)
            .placement(Placement::BottomEnd)
            .width(if compact { 260.0 } else { 310.0 })
            .on_dismiss({
                move |_, cx| {
                    this.update(cx, |p, cx| {
                        p.wt_open = false;
                        cx.notify();
                    });
                }
            })
            .trigger(trigger)
            .child(menu);

        let busy = self.model.read(cx).gate().is_busy();
        let upstream = st.upstream.is_some();
        let pull_label = if st.behind > 0 {
            format!("Pull ↓{}", st.behind)
        } else {
            "Pull".to_string()
        };
        let (push_label, push_op) = match (&st.branch, upstream) {
            (Some(b), false) => (
                "Publicar".to_string(),
                GitOp::PublishBranch { branch: b.clone() },
            ),
            (_, _) if st.ahead > 0 => (
                format!("Push ↑{}", st.ahead),
                GitOp::Action(GitAction::Push),
            ),
            _ => ("Push".to_string(), GitOp::Action(GitAction::Push)),
        };
        let sync = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.0))
            .child(
                Button::tonal("git-fetch", &theme, "Fetch")
                    .disabled(busy)
                    .on_click(self.act(GitOp::Action(GitAction::Fetch))),
            )
            .child(
                Button::tonal("git-pull", &theme, pull_label)
                    .disabled(busy)
                    .on_click(self.act(GitOp::Action(GitAction::Pull))),
            )
            .child(
                Button::tonal("git-push", &theme, push_label)
                    .disabled(busy)
                    .on_click(self.act(push_op)),
            )
            .when(!in_tabs, |d| {
                let this = this_branches;
                d.child(
                    Button::tonal("git-branches", &theme, "Ramas")
                        .icon(Icon::GitBranch)
                        .tooltip("Explorar ramas y compararlas")
                        .on_click(move |_, _, cx| {
                            this.update(cx, |p, cx| p.open_explorer(Tab::Branches, cx))
                        }),
                )
            })
            .when(!in_tabs, |d| {
                let this = this_repos;
                d.child(
                    Button::tonal("git-repos", &theme, "Repos")
                        .icon(Icon::Folder)
                        .tooltip("Repositorios de los proyectos y de las carpetas configuradas")
                        .on_click(move |_, _, cx| {
                            this.update(cx, |p, cx| p.open_explorer(Tab::Repos, cx))
                        }),
                )
            })
            .when_some(self.pr_header_pill(cx), |d, pill| d.child(pill));

        let mut col = div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.0))
                    // The branch keeps at least 150 px: a narrow panel wraps the switchers below
                    // instead of painting them over the branch name.
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(150.0))
                            .flex()
                            .overflow_hidden()
                            .child(pill),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .when_some(repo_switcher, |d, s| d.child(s))
                            .child(popover),
                    ),
            )
            .child(sync);
        let gate = self.model.read(cx).gate().clone();
        if let Some(card) = gate_card(&theme, &gate, Slot::Header, &self.model) {
            col = col.child(card);
        }
        if let Some(e) = self.model.read(cx).quiet_error() {
            col = col.child(quiet_error_card(&theme, e, &self.model));
        }
        if let Some(pending) = self.model.read(cx).gitignore_confirm().cloned() {
            col = col.child(gitignore_card(&theme, &pending, &self.model));
        }
        col.into_any_element()
    }

    fn worktree_menu(
        &mut self,
        data: &GitData,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let current = self.model.read(cx).root().map(std::path::Path::to_path_buf);
        let this = cx.entity();
        let wt_scroll = self.scroll_handle("git-wt-scroll");
        let mut list = ScrollArea::new("git-wt-scroll", &theme)
            .track_scroll(wt_scroll)
            .w_full()
            .max_h(px(380.0))
            .flex()
            .flex_col()
            .gap(px(2.0));
        for w in data.worktrees.iter() {
            let is_current = current.as_deref().is_some_and(|r| same_path(r, &w.path));
            list = list.child(self.worktree_row(w, is_current, &this));
        }
        let mut col = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .font_family(theme.typography.ui_family)
            .child(list);
        let toggle = {
            let this = this.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                this.update(cx, |p, cx| {
                    p.wt_new = !p.wt_new;
                    cx.notify();
                });
            }
        };
        col = col.child(
            div().pt(px(6.0)).child(
                GhostButton::new("git-wt-new", &theme, "Nuevo worktree…")
                    .icon(Icon::Plus)
                    .on_click(toggle),
            ),
        );
        if self.wt_new {
            let name = self.wt_name.read(cx).text().to_string();
            let problem = if name.trim().is_empty() {
                None
            } else {
                git_svc::validate_worktree_name(name.trim())
                    .err()
                    .map(|e| e.to_string())
            };
            let ready = !name.trim().is_empty() && problem.is_none();
            let model = self.model.clone();
            let this2 = this;
            col = col
                .child(self.input_box(&self.wt_name, false, window, cx))
                .when_some(problem, |d, p| {
                    d.child(
                        div()
                            .px(px(4.0))
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.error)
                            .child(p),
                    )
                })
                .child(
                    div().pt(px(4.0)).flex().flex_row().gap(px(6.0)).child(
                        Button::tonal("git-wt-create", &theme, "Crear")
                            .disabled(!ready)
                            .tooltip(
                                "Crea la rama selachi/<nombre> y su carpeta junto al repositorio",
                            )
                            .on_click(move |_, _, cx| {
                                let name =
                                    this2.read(cx).wt_name.read(cx).text().trim().to_string();
                                model.update(cx, |m, cx| {
                                    m.request(GitOp::CreateWorktree { name }, cx)
                                });
                            }),
                    ),
                );
        }
        col.into_any_element()
    }

    fn worktree_row(&self, w: &Worktree, is_current: bool, this: &Entity<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let (name, branch) = worktree_label(w);
        let path = w.path.clone();
        // Rows are keyed by the worktree's path: a list that grows or reorders keeps each row's state.
        let key = path.display().to_string();
        let model = self.model.clone();
        let pick = {
            let (model, this, path) = (model.clone(), this.clone(), path.clone());
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if is_current {
                    return;
                }
                this.update(cx, |p, cx| {
                    p.wt_open = false;
                    cx.notify();
                });
                model.update(cx, |m, cx| m.switch_worktree(path.clone(), cx));
            }
        };
        let dirty = w.dirty == Some(true);
        let main = div()
            .id(SharedString::from(format!("git-wt-{key}")))
            .block_mouse_except_scroll()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .when(!is_current, |d| d.cursor_pointer())
            .child(
                div()
                    .size(px(7.0))
                    .flex_none()
                    .rounded_full()
                    .when(dirty, |d| d.bg(c.accent)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_md))
                            .text_color(c.text)
                            .child(truncate_middle(&name, 26)),
                    )
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.muted)
                            .child(truncate_middle(&branch, 30)),
                    ),
            )
            .when(is_current, |d| d.child(tag(&theme, "actual")))
            .on_click(pick);
        let (m_edit, m_rm) = (model.clone(), model);
        let (p_edit, p_rm) = (path.clone(), path);
        let removable = !w.is_main && !is_current;
        let force = dirty;
        div()
            .w_full()
            .h(px(40.0))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .px(px(8.0))
            .rounded(px(Radius::CONTROL))
            .when(is_current, |d| d.bg(c.surface_3))
            .when(!is_current, |d| d.hover(move |s| s.bg(c.surface_2)))
            .child(main)
            .child(
                GhostButton::new(
                    SharedString::from(format!("git-wt-edit-{key}")),
                    &theme,
                    "Editor",
                )
                .tooltip("Abrir en el editor")
                .on_click(move |_, _, cx| {
                    m_edit.update(cx, |m, cx| m.open_in_editor(&p_edit, cx));
                }),
            )
            .when(removable, |d| {
                d.child(mini_button(
                    format!("git-wt-rm-{key}"),
                    &theme,
                    "×",
                    "Eliminar worktree…",
                    move |_, _, cx| {
                        let op = GitOp::RemoveWorktree {
                            path: p_rm.clone(),
                            force,
                        };
                        m_rm.update(cx, |m, cx| m.request(op, cx));
                    },
                ))
            })
            .into_any_element()
    }
}
