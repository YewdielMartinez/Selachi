//! The "Repositorios" view: every repository of the open projects and of the configured folders,
//! with its branch, changes, ahead / behind, last activity and four actions per row.
//!
//! * Filters are chips (one at a time): all, with changes, ahead or behind, no activity for N days.
//! * The list is virtual and comes from the cache of the model. Only "Actualizar" and "Fetch
//!   todos" rescan or touch the network.
//! * The row actions are host events ([`RepoEvent`]) except "Ver historial", which points the panel
//!   at that repository and opens its history.

use std::path::PathBuf;
use std::time::SystemTime;

use git_svc::{RepoFilter, RepoSummary};
use gpui::{
    AnyElement, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    Styled, div, prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::{Button, ContextMenu, Icon, IconButton, MenuItem, Pill, Spinner, VirtualList};

use super::{GitPanel, Tab};
use crate::fmt::{plural, relative_time, truncate_end, truncate_middle, unix_secs};
use crate::model::{GitModel, RepoEvent, RepoLoad};
use crate::widgets::empty_state;

/// Height of a repository row.
const ROW_H: f32 = 74.0;
/// Characters of a path shown before the middle is cut.
const PATH_MAX: usize = 40;
/// Characters of a branch name shown.
const BRANCH_MAX: usize = 18;

/// Label of a filter chip.
fn filter_label(f: RepoFilter, stale_days: u32) -> String {
    match f {
        RepoFilter::All => "Todos".into(),
        RepoFilter::WithChanges => "Con cambios".into(),
        RepoFilter::Diverged => "Por subir/bajar".into(),
        RepoFilter::Stale => format!("Sin actividad ({stale_days} d)"),
    }
}

/// "↑2 ↓1", or `None` when the branch is in sync (or has no upstream).
pub fn sync_text(ahead: u32, behind: u32) -> Option<String> {
    match (ahead, behind) {
        (0, 0) => None,
        (a, 0) => Some(format!("↑{a}")),
        (0, b) => Some(format!("↓{b}")),
        (a, b) => Some(format!("↑{a} ↓{b}")),
    }
}

/// Branch label of a row: the name, or what the detached / unborn state is.
fn branch_label(r: &RepoSummary) -> String {
    match (&r.branch, r.detached) {
        (Some(b), _) => truncate_end(b, BRANCH_MAX),
        (None, true) => "HEAD suelto".into(),
        (None, false) => "sin rama".into(),
    }
}

impl GitPanel {
    /// The "Repositorios" view. Reads the cache (the first time, scans) and never scans on its own
    /// afterwards.
    pub(super) fn repos_view(&mut self, cx: &mut gpui::Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        self.model.update(cx, |m, cx| m.ensure_repos(cx));
        let (rows, load, filter, stale_days, fetching, fetch_failed) = {
            let r = self.model.read(cx).repos();
            (
                r.rows.clone(),
                r.load,
                r.filter,
                r.stale_days,
                r.fetching,
                r.fetch_failed,
            )
        };
        let now = unix_secs(SystemTime::now());
        let shown: Vec<RepoSummary> = rows
            .iter()
            .filter(|r| filter.matches(r, now, stale_days))
            .cloned()
            .collect();
        let busy = fetching || load == RepoLoad::Scanning;
        let model = self.model.clone();
        let this = cx.entity();

        let chips = div()
            .flex_none()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(4.0))
            .children(RepoFilter::ALL.into_iter().map(|f| {
                let model = model.clone();
                Pill::compact(
                    SharedString::from(format!("git-repos-filter-{f:?}")),
                    &theme,
                )
                .label(filter_label(f, stale_days))
                .active(filter == f)
                .on_click(move |_, _, cx| model.update(cx, |m, cx| m.set_repo_filter(f, cx)))
            }));

        let with_changes = rows.iter().filter(|r| r.changes > 0).count();
        let summary = format!(
            "{} · {} con cambios",
            plural(rows.len(), "repo", "repos"),
            with_changes
        );
        let reload_model = model.clone();
        let fetch_model = model.clone();
        let toolbar = div()
            .flex_none()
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
                    .text_ellipsis()
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(theme.colors.muted)
                    .child(summary),
            )
            .child(
                IconButton::new("git-repos-reload", &theme, Icon::Update)
                    .size(26.0)
                    .icon_size(14.0)
                    .tooltip("Actualizar la lista (no toca la red)")
                    .disabled(busy)
                    .on_click(move |_, _, cx| reload_model.update(cx, |m, cx| m.reload_repos(cx))),
            );
        let fetch_row = div().flex_none().w_full().child(
            Button::tonal("git-repos-fetch", &theme, "Fetch todos")
                .icon(Icon::Upload)
                .tooltip("git fetch --all en cada repositorio de la lista (usa la red)")
                .disabled(busy || rows.is_empty())
                .on_click(move |_, _, cx| fetch_model.update(cx, |m, cx| m.fetch_repos(cx))),
        );

        let status: Option<AnyElement> = if fetching {
            Some(muted_line(
                &theme,
                "Trayendo cambios de cada repositorio…",
                true,
            ))
        } else if load == RepoLoad::Scanning && rows.is_empty() {
            Some(muted_line(&theme, "Buscando repositorios…", true))
        } else if load == RepoLoad::Ready && rows.is_empty() {
            Some(empty_state(
                &theme,
                "Sin repositorios",
                "Abre un proyecto o añade carpetas en repo_roots (configuración, sección [git]).",
            ))
        } else if fetch_failed > 0 {
            Some(muted_line(
                &theme,
                &format!(
                    "No se pudo traer de {} (sin red, sin acceso o sin remoto).",
                    plural(fetch_failed, "repositorio", "repositorios")
                ),
                false,
            ))
        } else if shown.is_empty() {
            Some(muted_line(
                &theme,
                "Ningún repositorio cumple este filtro.",
                false,
            ))
        } else {
            None
        };

        let list = (!shown.is_empty()).then(|| {
            let t = theme;
            let count = shown.len();
            let model = model.clone();
            VirtualList::new("git-repos", count, ROW_H, move |range, _, _| {
                range
                    .filter_map(|i| shown.get(i))
                    .map(|r| repo_row(&t, r, now, &model, &this))
                    .collect()
            })
            .theme(&theme)
            .w_full()
            .flex_1()
            .min_h_0()
            .track_scroll(self.repos_scroll.clone())
            .has_more(false)
            .end_label("")
        });

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(chips)
            .child(toolbar)
            .child(fetch_row)
            .when_some(status, |d, s| d.child(s))
            .when_some(list, |d, l| d.child(l))
            .into_any_element()
    }
}

/// A line of muted text, optionally led by a spinner.
fn muted_line(theme: &Theme, text: &str, spinner: bool) -> AnyElement {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .text_size(px(theme.typography.ui_size_xs))
        .text_color(theme.colors.muted)
        .when(spinner, |d| d.child(Spinner::new(theme.colors.accent)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .child(text.to_string()),
        )
        .into_any_element()
}

/// One repository: name, branch and counters on the first line, path and last activity on the
/// second, and the four actions on the right.
fn repo_row(
    theme: &Theme,
    r: &RepoSummary,
    now: i64,
    model: &Entity<GitModel>,
    panel: &Entity<GitPanel>,
) -> AnyElement {
    let c = theme.colors;
    let key = r.root.to_string_lossy().replace('\\', "/");
    let mono = theme.typography.mono_family;
    let small = px(theme.typography.ui_size_xs);

    // Line 1: the name, and the ahead / behind counters when there are any.
    let mut first = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .w_full()
        .min_w_0()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.text)
                .child(r.name.clone()),
        );
    if let Some(sync) = sync_text(r.ahead, r.behind) {
        first = first.child(
            div()
                .flex_none()
                .font_family(mono)
                .text_size(small)
                .text_color(c.accent)
                .child(sync),
        );
    }

    // Line 2: the folder.
    let path = div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_size(small)
        .text_color(c.muted)
        .child(truncate_middle(&key, PATH_MAX));

    // Line 3: branch, changes and last activity.
    let dot = || div().flex_none().child("·");
    let mut meta = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(small)
        .text_color(c.muted)
        .child(div().flex_none().font_family(mono).child(branch_label(r)));
    if r.changes > 0 {
        meta = meta.child(dot()).child(
            div()
                .flex_none()
                .text_color(c.warning)
                .child(plural(r.changes, "cambio", "cambios")),
        );
    }
    meta = meta
        .child(dot())
        .child(div().flex_none().child(match r.last_commit {
            Some(t) => relative_time(t, now),
            None => "sin commits".into(),
        }));

    // Actions: host events, except the history, which points this panel at the repository.
    let event_button = |id: &str, icon: Icon, tip: &'static str, make: fn(PathBuf) -> RepoEvent| {
        let model = model.clone();
        let path = r.root.clone();
        IconButton::new(SharedString::from(format!("repo-{id}-{key}")), theme, icon)
            .size(26.0)
            .icon_size(14.0)
            .tooltip(tip)
            .on_click(move |_, _, cx| {
                let event = make(path.clone());
                model.update(cx, |m, cx| m.emit_repo_event(event, cx));
            })
    };
    let history = {
        let model = model.clone();
        let panel = panel.clone();
        let path = r.root.clone();
        IconButton::new(
            SharedString::from(format!("repo-history-{key}")),
            theme,
            Icon::History,
        )
        .size(26.0)
        .icon_size(14.0)
        .tooltip("Ver historial de este repositorio")
        .on_click(move |_, _, cx| {
            let path = path.clone();
            model.update(cx, |m, cx| m.open_repo_history(path, cx));
            panel.update(cx, |p, cx| p.open_explorer(Tab::History, cx));
        })
    };
    let actions = div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .child(event_button(
            "project",
            Icon::FolderPlus,
            "Abrir como proyecto",
            |path| RepoEvent::OpenProject { path },
        ))
        .child(event_button(
            "terminal",
            Icon::Terminal,
            "Abrir terminal aquí",
            |path| RepoEvent::OpenTerminal { path },
        ))
        .child(event_button(
            "explorer",
            Icon::FolderOpen,
            "Mostrar en el Explorador",
            |path| RepoEvent::RevealInExplorer { path },
        ))
        .child(history);

    let row_dbg = format!("repo-row-{key}");
    let menu_items = repo_menu_items(model, panel, r);
    let row = div()
        .id(SharedString::from(format!("repo-row-{key}")))
        .debug_selector(move || row_dbg)
        .w_full()
        .h_full()
        .px(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .rounded(px(Radius::CONTROL))
        .hover(move |s| s.bg(c.surface_2))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(first)
                .child(path)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(meta)
                        .child(actions),
                ),
        );
    ContextMenu::new(format!("repo-ctx-{key}"), theme)
        .fill(true)
        .items(menu_items)
        .target(row)
        .into_any_element()
}

/// The right-click actions of a repository row: the same four as its buttons, plus the path.
fn repo_menu_items(
    model: &Entity<GitModel>,
    panel: &Entity<GitPanel>,
    r: &RepoSummary,
) -> Vec<MenuItem> {
    let event =
        |id: &'static str, label: &'static str, icon: Icon, make: fn(PathBuf) -> RepoEvent| {
            let (model, path) = (model.clone(), r.root.clone());
            MenuItem::action(id, label)
                .icon(icon)
                .on_select(move |_, cx| {
                    let event = make(path.clone());
                    model.update(cx, |m, cx| m.emit_repo_event(event, cx));
                })
        };
    let history = {
        let (model, panel, path) = (model.clone(), panel.clone(), r.root.clone());
        MenuItem::action("repo-ctx-history", "Ver historial")
            .icon(Icon::History)
            .on_select(move |_, cx| {
                let path = path.clone();
                model.update(cx, |m, cx| m.open_repo_history(path, cx));
                panel.update(cx, |p, cx| p.open_explorer(Tab::History, cx));
            })
    };
    let copy = {
        let text = r.root.display().to_string();
        MenuItem::action("repo-ctx-copy", "Copiar ruta")
            .icon(Icon::Copy)
            .on_select(move |_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()))
            })
    };
    vec![
        event(
            "repo-ctx-project",
            "Abrir como proyecto",
            Icon::FolderPlus,
            |path| RepoEvent::OpenProject { path },
        ),
        event(
            "repo-ctx-terminal",
            "Abrir terminal aquí",
            Icon::Terminal,
            |path| RepoEvent::OpenTerminal { path },
        ),
        event(
            "repo-ctx-explorer",
            "Mostrar en el Explorador",
            Icon::FolderOpen,
            |path| RepoEvent::RevealInExplorer { path },
        ),
        history,
        MenuItem::separator(),
        copy,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_text_shows_only_what_differs() {
        assert_eq!(sync_text(0, 0), None);
        assert_eq!(sync_text(2, 0).as_deref(), Some("↑2"));
        assert_eq!(sync_text(0, 3).as_deref(), Some("↓3"));
        assert_eq!(sync_text(1, 4).as_deref(), Some("↑1 ↓4"));
    }

    #[test]
    fn filter_labels_show_the_threshold() {
        assert_eq!(filter_label(RepoFilter::Stale, 45), "Sin actividad (45 d)");
        assert_eq!(filter_label(RepoFilter::Diverged, 45), "Por subir/bajar");
    }
}
