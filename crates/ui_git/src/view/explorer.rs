//! The history browser and the branch explorer: commit list with graph lanes, search, the detail
//! of a commit (message, files, inline diff), the branch list and comparisons.
//!
//! * Compact (tabs): "Historial" and "Ramas" are tabs; a selected commit replaces the list (with a
//!   back button).
//! * Wider: they open as a full view (header button "Ramas", history header "Ver todo") with a
//!   small bar to switch; from [`SPLIT_FROM_PX`] the list and the detail sit side by side.

use std::time::Duration;

use git_svc::{Branch, CommitFileStatus, CompareMode, LogEntry, RefKind, RefLabel};
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Entity, FontWeight, SharedString, Window, div,
    prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::{ContextMenu, GhostButton, Icon, MenuItem, RowMenus, TabItem, Tabs, Tooltip, icon};

use super::{ComparePick, GitPanel, Tab, TextFieldEvent};
use crate::data::{DiffTarget, GitData, revision_to_open};
use crate::fmt::{relative_time, truncate_end};
use crate::graph::{COLORS, GraphRow};
use crate::model::GitModel;
use crate::widgets::hover_only;

/// Measured width from which the list and the detail sit side by side.
pub const SPLIT_FROM_PX: f32 = 620.0;
/// Height of a commit or branch row.
const ROW_H: f32 = 44.0;
/// Width of one graph column.
const COL_W: f32 = 12.0;
/// Files of a commit listed before "Mostrar todos".
const FILES_LIMIT: usize = 200;
/// Commits of a comparison listed.
const COMPARE_ROWS: usize = 40;
/// The label the "Comparar…" picker uses for the working tree.
pub const WORKTREE: &str = "árbol de trabajo";

mod branches;
mod compare;
mod graph;
mod history;
#[cfg(test)]
mod tests;

use self::graph::{graph_cell, lane_colors, ref_pill};

// ---------------------------------------------------------------------------------------------
// The panel's explorer views
// ---------------------------------------------------------------------------------------------

impl GitPanel {
    /// Opens the history / branches as a full view (wide layouts) or switches the tab (compact).
    pub fn open_explorer(&mut self, tab: Tab, cx: &mut gpui::Context<Self>) {
        if self.is_compact() {
            self.tab = tab;
        } else {
            self.full = Some(tab);
        }
        cx.notify();
    }

    /// The full explorer view currently open, if any.
    pub fn explorer(&self) -> Option<Tab> {
        self.full
    }

    pub fn close_explorer(&mut self, cx: &mut gpui::Context<Self>) {
        if self.full.take().is_some() {
            cx.notify();
        }
    }

    /// A comparison was started from a menu: show the branches tab once.
    pub(super) fn take_compare_request(&mut self, cx: &mut gpui::Context<Self>) {
        if self.model.update(cx, |m, _| m.take_compare_request()) {
            self.cmp_pick = None;
            self.open_explorer(Tab::Branches, cx);
        }
    }

    /// "Comparar…": fills the picker from the current branch and the working tree.
    pub(super) fn open_compare_picker(&mut self, cx: &mut gpui::Context<Self>) {
        let current = self
            .model
            .read(cx)
            .data()
            .and_then(|d| d.status.branch.clone())
            .unwrap_or_else(|| "HEAD".into());
        self.cmp_a.update(cx, |f, cx| f.set_text(&current, cx));
        self.cmp_b.update(cx, |f, cx| f.set_text(WORKTREE, cx));
        self.cmp_pick = Some(ComparePick { side_a: false });
        self.model.update(cx, |m, cx| m.ensure_history(cx));
        self.open_explorer(Tab::Branches, cx);
    }

    /// Runs the comparison configured in the picker (Enter or "Comparar").
    pub(super) fn run_compare_pick(&mut self, cx: &mut gpui::Context<Self>) {
        if self.cmp_pick.is_none() {
            return;
        }
        let a = self.cmp_a.read(cx).text().trim().to_string();
        let b = self.cmp_b.read(cx).text().trim().to_string();
        if a.is_empty() || b.is_empty() {
            return;
        }
        let target = (b != WORKTREE).then_some(b.as_str());
        let mode = self.compare_mode;
        self.cmp_pick = None;
        self.model
            .update(cx, |m, cx| m.compare(&a, target, mode, cx));
    }

    fn split(&self) -> bool {
        !self.is_compact() && self.width() >= SPLIT_FROM_PX
    }

    /// The bar of the full view: back to the changes, and the two explorers.
    pub(super) fn explorer_full(
        &mut self,
        tab: Tab,
        data: &GitData,
        window: &Window,
        cx: &mut gpui::Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let this = cx.entity();
        let back = {
            let this = this.clone();
            GhostButton::new("git-exp-back", &theme, "‹ Cambios")
                .on_click(move |_, _, cx| this.update(cx, |p, cx| p.close_explorer(cx)))
        };
        // The three explorers as one tab bar; the index maps back to the `Tab` it opens.
        const EXPLORER_TABS: [Tab; 3] = [Tab::History, Tab::Branches, Tab::Repos];
        let selected = EXPLORER_TABS.iter().position(|t| *t == tab).unwrap_or(0);
        let tabs = Tabs::new(
            "git-exp-tabs",
            &theme,
            [
                TabItem::new("Historial").icon(Icon::History),
                TabItem::new("Ramas").icon(Icon::GitBranch),
                TabItem::new("Repos").icon(Icon::Folder),
            ],
        )
        .compact(true)
        .selected(selected)
        .on_change(move |ix, _, cx| {
            if let Some(&t) = EXPLORER_TABS.get(ix) {
                this.update(cx, |p, cx| p.open_explorer(t, cx));
            }
        });
        let bar = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(back)
            .child(tabs);
        let body = match tab {
            Tab::Branches => self.branches_view(data, window, cx),
            Tab::Repos => self.repos_view(cx),
            _ => self.history_view(window, cx),
        };
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(bar)
            .child(body)
            .into_any_element()
    }

    /// A text field inside the tone box, same look as the commit box fields.
    fn input_box_plain(&self, field: &Entity<ui_kit::TextField>, _cx: &App) -> gpui::Div {
        let c = self.ctx.theme.colors;
        div()
            .w_full()
            .px(px(10.0))
            .h(px(32.0))
            .flex()
            .items_center()
            .rounded(px(Radius::PILL))
            .bg(c.surface_3)
            .border_1()
            .border_color(c.surface_3)
            .child(field.clone())
    }

    pub(super) fn hist_search_event(&mut self, ev: &TextFieldEvent, cx: &mut gpui::Context<Self>) {
        match ev {
            TextFieldEvent::Changed => {
                // Typing waits a moment so a word costs one `git log`, not one per key.
                self.hist_debounce = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(300))
                        .await;
                    let _ = this.update(cx, |p, cx| p.apply_history_query(cx));
                }));
                cx.notify();
            }
            TextFieldEvent::Submit => {
                self.hist_debounce = None;
                self.apply_history_query(cx);
            }
            TextFieldEvent::Cancel => {
                self.hist_search.update(cx, |f, cx| f.set_text("", cx));
            }
            _ => {}
        }
    }

    fn apply_history_query(&mut self, cx: &mut gpui::Context<Self>) {
        let q = self.hist_search.read(cx).text().to_string();
        self.model.update(cx, |m, cx| m.set_history_query(&q, cx));
    }
}

/// Path and revision "Abrir el archivo en esta versión" uses for a row's diff target (a deleted
/// file comes from the side that still had it).
fn open_spec(target: &DiffTarget) -> (std::path::PathBuf, Option<String>) {
    let rev = revision_to_open(target);
    let path = match target {
        DiffTarget::Commit {
            old_path: Some(o),
            status: CommitFileStatus::Deleted,
            ..
        }
        | DiffTarget::Compare {
            old_path: Some(o),
            status: CommitFileStatus::Deleted,
            ..
        } => o.clone(),
        other => other.path().to_path_buf(),
    };
    (path, rev)
}

#[allow(clippy::too_many_arguments)] // every argument is a distinct paint input of one row
fn commit_row(
    theme: &Theme,
    e: &LogEntry,
    graph: Option<GraphRow>,
    cols: usize,
    selected: bool,
    marked: bool,
    budget: usize,
    now: i64,
    model: &Entity<GitModel>,
    menus: &RowMenus,
) -> AnyElement {
    let c = theme.colors;
    let (hash_sel, hash_mark) = (e.hash.clone(), e.hash.clone());
    let menu = menus.get(format!("commit-{}", e.hash));
    let items = commit_menu_items(model, e);
    let model = model.clone();
    let lane = graph.as_ref().map(|g| lane_colors(theme)[g.color % COLORS]);
    let refs: Vec<AnyElement> = e
        .refs
        .iter()
        .take(3)
        .map(|r| ref_pill(theme, r, lane))
        .chain((e.refs.len() > 3).then(|| {
            div()
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(c.muted)
                .child(format!("+{}", e.refs.len() - 3))
                .into_any_element()
        }))
        .collect();
    let sub = format!(
        "{} · {} · {}",
        e.short_hash,
        truncate_end(&e.author, 22),
        relative_time(e.timestamp, now)
    );
    let row = div()
        .id(SharedString::from(format!("commit-{}", e.hash)))
        .group("git-commit-row")
        .debug_selector({
            let sel = format!("git-commit-row-{}", e.hash);
            move || sel
        })
        .w_full()
        .h_full()
        .px(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(Radius::CONTROL))
        .cursor_pointer()
        .when(selected, |d| d.bg(c.surface_3))
        .when(marked, |d| d.border_1().border_color(c.accent))
        .when(!selected && !marked, |d| {
            d.hover(move |s| s.bg(c.surface_2))
        })
        .tooltip(Tooltip::text(theme, format!("{}\n{}", e.hash, e.subject)))
        .on_click(move |ev: &ClickEvent, _, cx| {
            if ev.modifiers().control {
                model.update(cx, |m, cx| m.toggle_marked(&hash_mark, cx));
            } else {
                model.update(cx, |m, cx| m.select_commit(&hash_sel, cx));
            }
        })
        .when_some(graph, |d, g| d.child(graph_cell(theme, g, cols, ROW_H)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(theme.typography.ui_size_md))
                                .text_color(c.text)
                                .child(truncate_end(&e.subject, budget)),
                        )
                        .children(refs),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(sub),
                ),
        )
        .child(hover_only(
            menu.more_button(format!("commit-{}", e.hash), theme),
            "git-commit-row",
        ));
    ContextMenu::new(format!("git-commit-ctx-{}", e.hash), theme)
        .handle(menu.handle())
        .fill(true)
        .items(items)
        .target(row)
        .into_any_element()
}

/// The right-click / "..." actions of a commit row.
fn commit_menu_items(model: &Entity<GitModel>, e: &LogEntry) -> Vec<MenuItem> {
    let action =
        |id: &'static str, label: &'static str, icon: Icon| MenuItem::action(id, label).icon(icon);
    let (hash, summary) = (e.hash.clone(), e.subject.clone());
    let on = |f: fn(&mut GitModel, &str, &str, &mut gpui::Context<GitModel>)| {
        let (model, hash, summary) = (model.clone(), hash.clone(), summary.clone());
        move |_: &mut Window, cx: &mut App| {
            model.update(cx, |m, cx| f(m, &hash, &summary, cx));
        }
    };
    vec![
        action("git-commit-ctx-open", "Ver el commit", Icon::ArrowUpRight)
            .on_select(on(|m, h, _, cx| m.select_commit(h, cx))),
        action("git-commit-ctx-review", "Abrir en revisión", Icon::Review)
            .on_select(on(|m, h, _, cx| m.open_commit_review(h, cx))),
        MenuItem::separator(),
        action(
            "git-commit-ctx-cmp-head",
            "Comparar con HEAD",
            Icon::GitBranch,
        )
        .on_select(on(|m, h, _, cx| {
            m.compare(h, Some("HEAD"), CompareMode::MergeBase, cx)
        })),
        action(
            "git-commit-ctx-cmp-wt",
            "Comparar con el árbol de trabajo",
            Icon::Files,
        )
        .on_select(on(|m, h, _, cx| {
            m.compare(h, None, CompareMode::MergeBase, cx)
        })),
        MenuItem::separator(),
        action(
            "git-commit-ctx-explain",
            "Explicar con agente",
            Icon::Agents,
        )
        .on_select(on(|m, h, _, cx| m.explain_commit(h, cx))),
        action(
            "git-commit-ctx-agent-review",
            "Revisar con agente",
            Icon::Review,
        )
        .on_select(on(|m, h, _, cx| m.review_commit(h, cx))),
        action("git-commit-ctx-mention", "Mencionar en el chat", Icon::Send)
            .on_select(on(|m, h, s, cx| m.mention_commit(h, s, cx))),
        MenuItem::separator(),
        action("git-commit-ctx-copy", "Copiar hash", Icon::Copy).on_select({
            let hash = hash.clone();
            move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(hash.clone()))
        }),
        action(
            "git-commit-ctx-checkout",
            "Ir a este commit",
            Icon::GitBranch,
        )
        .on_select(on(|m, h, _, cx| m.checkout_commit(h, cx))),
    ]
}

/// The right-click / "..." actions of a file of a commit (before the .gitignore ones).
fn commit_file_menu_items(
    model: &Entity<GitModel>,
    target: &DiffTarget,
    path: &std::path::Path,
) -> Vec<MenuItem> {
    let (m1, m2) = (model.clone(), model.clone());
    let (t1, t2) = (target.clone(), target.clone());
    let text = path.display().to_string();
    vec![
        MenuItem::action("git-cf-ctx-diff", "Ver el diff")
            .icon(Icon::Files)
            .on_select(move |_, cx| m1.update(cx, |m, cx| m.toggle_diff(t1.clone(), cx))),
        MenuItem::action("git-cf-ctx-open", "Abrir el archivo en esta versión")
            .icon(Icon::ArrowUpRight)
            .on_select(move |_, cx| {
                let (path, rev) = open_spec(&t2);
                if let Some(rev) = rev {
                    m2.update(cx, |m, cx| m.open_file_at(rev, path, None, cx));
                }
            }),
        MenuItem::action("git-cf-ctx-copy", "Copiar ruta")
            .icon(Icon::Copy)
            .on_select(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))),
    ]
}

/// The right-click / "..." actions of a branch row.
fn branch_menu_items(model: &Entity<GitModel>, b: &Branch) -> Vec<MenuItem> {
    let (m1, m2, m3) = (model.clone(), model.clone(), model.clone());
    let n1 = b.name.clone();
    let branch = b.clone();
    let (cmp_current, current_name) = (b.name.clone(), b.name.clone());
    vec![
        MenuItem::action("git-branch-ctx-open", "Ver la rama")
            .icon(Icon::ArrowUpRight)
            .on_select(move |_, cx| m1.update(cx, |m, cx| m.select_branch(&n1, cx))),
        MenuItem::action("git-branch-ctx-switch", "Cambiar a esta rama")
            .icon(Icon::GitBranch)
            .disabled(b.current)
            .on_select(move |_, cx| m2.update(cx, |m, cx| m.switch_to_branch(&branch, cx))),
        MenuItem::action("git-branch-ctx-cmp", "Comparar con la actual")
            .icon(Icon::GitBranch)
            .disabled(b.current)
            .on_select(move |_, cx| {
                m3.update(cx, |m, cx| m.compare_branch_with_current(&cmp_current, cx))
            }),
        MenuItem::separator(),
        MenuItem::action("git-branch-ctx-copy", "Copiar nombre")
            .icon(Icon::Copy)
            .on_select(move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(current_name.clone()))
            }),
    ]
}

fn branch_row(
    theme: &Theme,
    b: &Branch,
    selected: bool,
    budget: usize,
    now: i64,
    model: &Entity<GitModel>,
    menus: &RowMenus,
) -> AnyElement {
    let c = theme.colors;
    let name = b.name.clone();
    let menu = menus.get(format!("branch-{}", b.name));
    let items = branch_menu_items(model, b);
    let model = model.clone();
    let mut badges: Vec<AnyElement> = Vec::new();
    if b.current {
        badges.push(ref_pill(
            theme,
            &RefLabel {
                name: "actual".into(),
                kind: RefKind::Local,
                current: true,
            },
            None,
        ));
    }
    if b.ahead > 0 || b.behind > 0 {
        let mut s = String::new();
        if b.ahead > 0 {
            s.push_str(&format!("↑{}", b.ahead));
        }
        if b.behind > 0 {
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(&format!("↓{}", b.behind));
        }
        badges.push(
            div()
                .flex_none()
                .font_family(theme.typography.mono_family)
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(c.muted)
                .child(s)
                .into_any_element(),
        );
    }
    if b.gone {
        badges.push(
            div()
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(c.warning)
                .child("upstream eliminado")
                .into_any_element(),
        );
    }
    let sub = format!(
        "{} · {} · {}",
        b.short_hash,
        truncate_end(&b.subject, 40),
        relative_time(b.timestamp, now)
    );
    let row = div()
        .id(SharedString::from(format!("branch-{}", b.name)))
        .group("git-branch-row")
        .debug_selector({
            let sel = format!("git-branch-row-{}", b.name);
            move || sel
        })
        .w_full()
        .h_full()
        .px(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .rounded(px(Radius::CONTROL))
        .cursor_pointer()
        .when(selected, |d| d.bg(c.surface_3))
        .when(!selected, |d| d.hover(move |s| s.bg(c.surface_2)))
        .on_click(move |_, _, cx| model.update(cx, |m, cx| m.select_branch(&name, cx)))
        .child(icon(
            if b.remote {
                Icon::Upload
            } else {
                Icon::GitBranch
            },
            16.0,
            if b.current { c.accent } else { c.muted },
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(theme.typography.ui_size_md))
                                .font_weight(if b.current {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(c.text)
                                .child(truncate_end(&b.name, budget)),
                        )
                        .children(badges),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(sub),
                ),
        )
        .child(hover_only(
            menu.more_button(format!("branch-{}", b.name), theme),
            "git-branch-row",
        ));
    ContextMenu::new(format!("git-branch-ctx-{}", b.name), theme)
        .handle(menu.handle())
        .fill(true)
        .items(items)
        .target(row)
        .into_any_element()
}
