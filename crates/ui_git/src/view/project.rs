//! The repository switcher: which repository of the project folder the panel shows.
//!
//! Two faces of the same list ([`GitModel::project_repos`]):
//!
//! * a [`Pill`] + [`Popover`] in the header, shown when the folder offers more than one
//!   repository (`work/api` and `work/web` under `work`, a repository with nested ones);
//! * a list in place of the "not a repository" dead end, when the folder itself is not a
//!   repository but holds some.
//!
//! Picking a row calls [`GitModel::pick_repo`]: status, history and graph follow it.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::*, px,
};
use panel_api::Icon;
use theme::{Radius, Theme};
use ui_kit::{GhostButton, Pill, Placement, Popover, ScrollArea, Spinner, Tooltip, icon};

use super::GitPanel;
use crate::data::same_path;
use crate::fmt::truncate_middle;
use crate::model::GitModel;
use crate::widgets::tag;

/// The name a repository goes by in the list: its path below the project folder (`api`,
/// `services/web`), or its own folder name when it is the folder itself or lies outside it.
pub fn repo_label(project: Option<&Path>, repo: &Path) -> String {
    let own = || {
        repo.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| repo.display().to_string())
    };
    match project.and_then(|p| repo.strip_prefix(p).ok()) {
        Some(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().replace('\\', "/"),
        _ => own(),
    }
}

impl GitPanel {
    /// The header's switcher; `None` when the project folder offers a single repository (or none).
    pub(super) fn repo_switcher(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let (list, current, project) = {
            let m = self.model.read(cx);
            (
                m.project_repos().clone(),
                m.root().map(Path::to_path_buf),
                m.target_host().map(Path::to_path_buf),
            )
        };
        if list.len() < 2 {
            return None;
        }
        let name = current
            .as_deref()
            .map(|r| repo_label(project.as_deref(), r))
            .unwrap_or_else(|| "repositorio".into());
        let compact = self.is_compact();
        let this = cx.entity();
        let trigger = Pill::new("git-repo-trigger", &theme)
            .icon(Icon::GitBranch)
            .when(!compact, |p| p.label(truncate_middle(&name, 20)))
            .active(self.repo_open)
            .tooltip(format!(
                "Repositorio: {name} ({} en la carpeta)",
                list.len()
            ))
            .child(icon(Icon::ChevronDown, 16.0, c.muted))
            .on_click({
                let this = this.clone();
                move |_, _, cx| {
                    this.update(cx, |p, cx| {
                        p.repo_open = !p.repo_open;
                        cx.notify();
                    })
                }
            });
        let rows = self.repo_rows(&list, current.as_deref(), project.as_deref(), true, &this);
        let popover = Popover::new("git-repo-pop", &theme)
            .open(self.repo_open)
            .placement(Placement::BottomEnd)
            .width(if compact { 260.0 } else { 310.0 })
            .on_dismiss(move |_, cx| {
                this.update(cx, |p, cx| {
                    p.repo_open = false;
                    cx.notify();
                })
            })
            .trigger(trigger)
            .child(rows);
        Some(popover.into_any_element())
    }

    /// The body shown when the folder is not a repository: the repositories it holds, or `None`
    /// (the old message) when there are none. A spinner while they are still being searched.
    pub(super) fn repo_picker(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let (list, scanning, project) = {
            let m = self.model.read(cx);
            (
                m.project_repos().clone(),
                m.project_repos_scanning(),
                m.target_host().map(Path::to_path_buf),
            )
        };
        if scanning && list.is_empty() {
            return Some(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Spinner::new(c.accent))
                    .into_any_element(),
            );
        }
        if list.is_empty() {
            return None;
        }
        let this = cx.entity();
        let rows = self.repo_rows(&list, None, project.as_deref(), false, &this);
        let model = self.model.clone();
        Some(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(theme.typography.ui_size_md))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.text)
                        .child("Esta carpeta contiene varios repositorios"),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child("Elige cuál mostrar; se recuerda para este proyecto."),
                )
                .child(rows)
                .child(
                    GhostButton::new("git-repo-rescan", &theme, "Buscar de nuevo")
                        .icon(Icon::Update)
                        .on_click(move |_, _, cx| {
                            model.update(cx, |m, cx| m.reload_project_repos(cx))
                        }),
                )
                .into_any_element(),
        )
    }

    /// The scrollable list of repositories. `popover`: picking also closes the header menu.
    fn repo_rows(
        &mut self,
        list: &[PathBuf],
        current: Option<&Path>,
        project: Option<&Path>,
        popover: bool,
        this: &Entity<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let id = if popover {
            "git-repo-scroll"
        } else {
            "git-repo-scroll-page"
        };
        let scroll = self.scroll_handle(id);
        let mut col = ScrollArea::new(id, &theme)
            .track_scroll(scroll)
            .w_full()
            .max_h(px(380.0))
            .flex()
            .flex_col()
            .gap(px(2.0));
        for path in list {
            let is_current = current.is_some_and(|r| same_path(r, path));
            col = col.child(repo_row(
                &theme,
                &repo_label(project, path),
                path,
                is_current,
                popover,
                &self.model,
                this,
            ));
        }
        col.into_any_element()
    }
}

/// One repository row: name, full path underneath, "actual" tag on the shown one.
fn repo_row(
    theme: &Theme,
    label: &str,
    path: &Path,
    is_current: bool,
    popover: bool,
    model: &Entity<GitModel>,
    this: &Entity<GitPanel>,
) -> AnyElement {
    let c = theme.colors;
    let key = path.display().to_string();
    let pick = {
        let (model, this, path) = (model.clone(), this.clone(), path.to_path_buf());
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            if is_current {
                return;
            }
            if popover {
                this.update(cx, |p, cx| {
                    p.repo_open = false;
                    cx.notify();
                });
            }
            model.update(cx, |m, cx| m.pick_repo(path.clone(), cx));
        }
    };
    div()
        .id(SharedString::from(format!("git-repo-{key}")))
        .w_full()
        .h(px(40.0))
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(8.0))
        .rounded(px(Radius::CONTROL))
        .when(is_current, |d| d.bg(c.surface_3))
        .when(!is_current, |d| {
            d.cursor_pointer().hover(move |s| s.bg(c.surface_2))
        })
        .tooltip(Tooltip::text(theme, key.clone()))
        .child(icon(Icon::GitBranch, 16.0, c.muted))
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
                        .child(truncate_middle(label, 30)),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(truncate_middle(&key, 40)),
                ),
        )
        .when(is_current, |d| d.child(tag(theme, "actual")))
        .on_click(pick)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_relative_to_the_project_folder() {
        let project = Path::new("/work");
        assert_eq!(repo_label(Some(project), Path::new("/work/api")), "api");
        assert_eq!(
            repo_label(Some(project), Path::new("/work/svc/web")),
            "svc/web"
        );
        // The project folder itself, or a repository outside it: its own name.
        assert_eq!(repo_label(Some(project), Path::new("/work")), "work");
        assert_eq!(repo_label(Some(project), Path::new("/other/x")), "x");
        assert_eq!(repo_label(None, Path::new("/other/x")), "x");
    }
}
