//! Sidebar content: the sections of `layout.sidebar.sections`, built from the open tabs.
//!
//! * `spaces` / `projects`: one row per project among the open tabs (git root, else cwd).
//! * `worktrees`: one row per distinct worktree (branch + project).
//! * `agents` / `threads`: the tab rows ([`TabInfo`] painted as [`ListRow`]: icon or status,
//!   title, branch, elapsed time), grouped by `group_by`. When the tabs live in the sidebar and
//!   neither section is enabled, the list is appended as "Pestañas" so tabs are never lost.
//!
//! Only real data is shown: nothing here comes from anywhere but the tabs and their git state.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

use gpui::{
    App, ClickEvent, Div, Entity, IntoElement, SharedString, Stateful, Window, div, prelude::*, px,
};
use panel_api::{TabId, TabInfo, format_elapsed};
use store::{Density, GroupBy, ResolvedLayout, SidebarSection};
use theme::Theme;
use ui_kit::{GhostButton, Icon, IconButton, ListRow, SectionLabel, icon};

use crate::grouping::{self, ProjectEntry, aggregate_status, group_tabs};
use crate::paths;
use crate::sidebar_view::{CloseFocusedRow, SidebarEvent, SidebarView, send};

/// A tab section switches from a flat list to kind groups (Chats, Terminales, Archivos,
/// Revisión) from this many tabs on, when the project sections already list the projects.
const KIND_GROUPS_FROM: usize = 7;

/// What one section of the sidebar lists. Each project is listed once: the first section that
/// shows it keeps it (so "Espacios" and "Proyectos" never repeat one another). A tab section
/// lists every tab once, in `tab_groups` (indices into the tabs).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SectionListing {
    pub section: SidebarSection,
    pub title: &'static str,
    pub projects: Vec<ProjectEntry>,
    pub tab_groups: Vec<grouping::Group>,
}

/// Pure: what each section of `sections` lists, in order.
pub(crate) fn listing(
    sections: &[SidebarSection],
    group_by: GroupBy,
    tabs: &[TabInfo],
) -> Vec<SectionListing> {
    let project_section = sections
        .iter()
        .any(|s| matches!(s, SidebarSection::Spaces | SidebarSection::Projects));
    let all_projects = grouping::projects(tabs);
    let mut listed: HashSet<PathBuf> = HashSet::new();
    sections
        .iter()
        .map(|&section| {
            let (projects, tab_groups) = match section {
                SidebarSection::Spaces | SidebarSection::Projects => {
                    let mine: Vec<ProjectEntry> = all_projects
                        .iter()
                        .filter(|p| !listed.contains(&p.root))
                        .cloned()
                        .collect();
                    listed.extend(mine.iter().map(|p| p.root.clone()));
                    (mine, Vec::new())
                }
                SidebarSection::Agents | SidebarSection::Threads => {
                    (Vec::new(), tab_groups(tabs, group_by, project_section))
                }
                SidebarSection::Worktrees => (Vec::new(), Vec::new()),
            };
            SectionListing {
                section,
                title: section_title(section),
                projects,
                tab_groups,
            }
        })
        .collect()
}

/// The groups of a tab section. Grouping by project would repeat the project sections above it,
/// so there it becomes kind groups when there are many tabs and a flat list when there are few.
fn tab_groups(tabs: &[TabInfo], group_by: GroupBy, project_section: bool) -> Vec<grouping::Group> {
    if group_by == GroupBy::Project && project_section {
        if tabs.len() >= KIND_GROUPS_FROM {
            return grouping::group_tabs_by_kind(tabs);
        }
        return group_tabs(tabs, GroupBy::None);
    }
    group_tabs(tabs, group_by)
}

/// The icon of a kind group header (`grouping::group_tabs_by_kind` labels).
pub(crate) fn kind_icon(label: &str) -> Option<Icon> {
    Some(match label {
        "Chats" => Icon::Chat,
        "Terminales" => Icon::Terminal,
        "Archivos" => Icon::Files,
        "Revisión" => Icon::Review,
        "Otros" => Icon::Dots,
        _ => return None,
    })
}

pub struct SidebarProps<'a> {
    pub theme: &'a Theme,
    pub layout: &'a ResolvedLayout,
    pub tabs: &'a [TabInfo],
    pub active: Option<TabId>,
    pub view: &'a Entity<SidebarView>,
    /// The tab row under the pointer (state kept by the shell).
    pub hovered_row: Option<TabId>,
    /// The column is glass: rows use translucent pills so the backdrop shows through.
    pub glass: bool,
}

fn section_title(section: SidebarSection) -> &'static str {
    match section {
        SidebarSection::Spaces => "Espacios",
        SidebarSection::Projects => "Proyectos",
        SidebarSection::Worktrees => "Worktrees",
        // The section lists tabs (a terminal, a chat, a file), not only agents.
        SidebarSection::Agents => "Pestañas",
        SidebarSection::Threads => "Hilos",
    }
}

/// The icon-only sidebar of the S class: an expand button (opens the full sidebar as an overlay)
/// and one icon per tab. Clicks select the tab; hovering shows its title.
pub fn sidebar_collapsed(p: &SidebarProps) -> Stateful<Div> {
    let theme = p.theme;
    let view = p.view.clone();
    let mut col = div()
        .id("sidebar-collapsed")
        .size_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.0))
        .py(px(8.0))
        .child(
            IconButton::new("sb-expand", theme, Icon::ChevronRight)
                .glass(p.glass)
                .tooltip("Expandir la barra lateral")
                .on_click(move |_, _, cx| send(&view, cx, SidebarEvent::ExpandOverlay)),
        );
    for info in p.tabs {
        let id = info.id;
        let view = p.view.clone();
        col = col.child(
            IconButton::new(
                SharedString::from(format!("sb-tab-{}", id.as_u64())),
                theme,
                info.icon.icon(),
            )
            .glass(p.glass)
            .active(Some(id) == p.active)
            .tooltip(info.title.clone())
            .on_click(move |_, _, cx| send(&view, cx, SidebarEvent::Select(id))),
        );
    }
    col
}

/// The scrollable body of the sidebar card.
pub fn sidebar_content(p: &SidebarProps) -> Stateful<Div> {
    let compact = p.layout.density == Density::Compact;
    let mut sections = p.layout.sidebar.sections.clone();
    let has_list = sections
        .iter()
        .any(|s| matches!(s, SidebarSection::Agents | SidebarSection::Threads));
    let forced = p.layout.tabs_position == store::TabsPosition::Sidebar && !has_list;
    if forced {
        sections.push(SidebarSection::Agents);
    }
    // A project section with nothing left to list (its projects are in an earlier section) is
    // not shown at all.
    let rows: Vec<SectionListing> = listing(&sections, p.layout.sidebar.group_by, p.tabs)
        .into_iter()
        .filter(|s| {
            !matches!(s.section, SidebarSection::Spaces | SidebarSection::Projects)
                || !s.projects.is_empty()
        })
        .collect();
    let labels = rows.len() > 1;
    let mut body = div()
        .id("sidebar-body")
        .size_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(if compact { 8.0 } else { 14.0 }))
        .p(px(if compact { 6.0 } else { 8.0 }));
    for s in rows {
        let mut block = div().flex().flex_col();
        if labels {
            block = block.child(
                div()
                    .px(px(10.0))
                    .pt(px(2.0))
                    .pb(px(4.0))
                    .child(SectionLabel::new(p.theme, s.title).uppercase(true)),
            );
        }
        block = match s.section {
            SidebarSection::Spaces => block.children(project_rows(p, &s.projects, true)),
            SidebarSection::Projects => block.children(project_rows(p, &s.projects, false)),
            SidebarSection::Worktrees => block.children(worktree_rows(p)),
            SidebarSection::Agents | SidebarSection::Threads => {
                block.child(tab_list(p, &s.tab_groups))
            }
        };
        body = body.child(block);
    }
    body
}

fn select(
    view: &Entity<SidebarView>,
    id: TabId,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let view = view.clone();
    move |_, _, cx| send(&view, cx, SidebarEvent::Select(id))
}

/// The projects of a section. `rich` (spaces) adds the aggregated status; the path is the second
/// line in both kinds, and the counter is the number of tabs of the project.
fn project_rows(
    p: &SidebarProps,
    entries: &[ProjectEntry],
    rich: bool,
) -> Vec<impl IntoElement + use<>> {
    entries
        .iter()
        .map(|e| {
            let members: Vec<&TabInfo> = p
                .tabs
                .iter()
                .filter(|t| grouping::project_key(t).as_deref() == Some(e.root.as_path()))
                .collect();
            let contains_active = members.iter().any(|t| Some(t.id) == p.active);
            let first = &p.tabs[e.first_tab];
            let mut row = ListRow::new((if rich { "space" } else { "project" }, first.id), p.theme)
                .icon(Icon::Folder)
                .glass(p.glass)
                .selected(contains_active)
                .on_click(select(p.view, first.id));
            row = row
                .title(e.name.clone())
                .subtitle(paths::breadcrumb(&e.root));
            if rich && let Some(s) = aggregate_status(members.iter().map(|t| t.status)) {
                row = row.status(s);
            }
            row = row.meta(format!("{}", e.tabs));
            row
        })
        .collect()
}

/// One row per distinct worktree that has a branch.
fn worktree_rows(p: &SidebarProps) -> Vec<impl IntoElement + use<>> {
    let mut seen: Vec<std::path::PathBuf> = Vec::new();
    let mut rows = Vec::new();
    for t in p.tabs {
        let (Some(root), Some(branch)) = (t.project_root.clone(), t.subtitle.clone()) else {
            continue;
        };
        if seen.contains(&root) {
            continue;
        }
        let selected = p
            .tabs
            .iter()
            .any(|o| o.project_root.as_ref() == Some(&root) && Some(o.id) == p.active);
        rows.push(
            ListRow::new(("worktree", t.id), p.theme)
                .icon(Icon::GitBranch)
                .glass(p.glass)
                .title(branch)
                .subtitle(grouping::project_name(&root))
                .selected(selected)
                .on_click(select(p.view, t.id)),
        );
        seen.push(root);
    }
    rows
}

/// The tabs as rows, in the given groups, plus the "new tab" action.
fn tab_list(p: &SidebarProps, groups: &[grouping::Group]) -> impl IntoElement + use<> {
    let view = p.view.clone();
    let mut col = div().flex().flex_col();
    for g in groups {
        if let Some(label) = g.label.clone() {
            let mark = kind_icon(&label).map(|ic| icon(ic, 12.0, p.theme.colors.muted));
            col = col.child(
                div()
                    .px(px(10.0))
                    .pt(px(6.0))
                    .pb(px(2.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .children(mark)
                    .child(SectionLabel::new(p.theme, label))
                    .child(
                        div()
                            .text_size(px(p.theme.typography.ui_size_xs))
                            .text_color(p.theme.colors.outline)
                            .child(g.tabs.len().to_string()),
                    ),
            );
        }
        for &ix in &g.tabs {
            col = col.child(tab_row(p, &p.tabs[ix]));
        }
    }
    col.child(
        div().mt(px(4.0)).child(
            GhostButton::new("sb-new-tab", p.theme, "Nueva pestaña")
                .icon(Icon::Plus)
                .on_click(move |_, _, cx| {
                    send(&view, cx, SidebarEvent::NewHere);
                }),
        ),
    )
}

/// A tab as a sidebar row, with a close button that appears on hover.
fn tab_row(p: &SidebarProps, info: &TabInfo) -> impl IntoElement + use<> {
    let theme = p.theme;
    let c = theme.colors;
    let id = info.id;
    let show_close = crate::unified_sidebar::close_visible(Some(id) == p.active, p.hovered_row, id);
    let view_hover = p.view.clone();
    let mut row = ListRow::new(("srow", id), theme)
        .on_hover(move |h, _, cx| view_hover.update(cx, |v, cx| v.set_row_hover(id, h, cx)))
        .icon(info.icon.icon())
        .when_some(crate::agents::agent_of(&info.icon), |r, m| {
            r.brand(m.path())
        })
        .glass(p.glass)
        .title(info.title.clone())
        .selected(Some(id) == p.active)
        .on_click(select(p.view, id));
    if let Some(s) = info.subtitle.clone() {
        row = row.subtitle(s);
    }
    if let Some(s) = info.status {
        row = row.status(s);
        if let Some(t) = info.last_activity.filter(|_| !show_close) {
            row = row.meta(format_elapsed(
                Instant::now().saturating_duration_since(t).as_secs(),
            ));
        }
    }
    let view = p.view.clone();
    let view_key = p.view.clone();
    let close_id: SharedString = format!("srow-close-{}", id.as_u64()).into();
    // Delete on the focused row (a tab stop of the `ListRow`) closes its tab; the shell asks
    // first when something runs in it.
    div()
        .relative()
        .key_context("SidebarRow")
        .on_action(move |_: &CloseFocusedRow, _, cx| {
            send(&view_key, cx, SidebarEvent::Close(id));
        })
        .child(row)
        .children(show_close.then(|| {
            div().absolute().right(px(8.0)).top(px(10.0)).child(
                IconButton::new(close_id, theme, Icon::Close)
                    .glass(p.glass)
                    .passthrough(true)
                    .size(22.0)
                    .icon_size(10.0)
                    .tooltip("Cerrar (Ctrl+W)")
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        send(&view, cx, SidebarEvent::Close(id));
                    }),
            )
        }))
        .text_color(c.text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use panel_api::{Icon, TabIcon};

    use SidebarSection as S;

    fn tab(n: u64, root: &str, icon: TabIcon) -> TabInfo {
        TabInfo {
            id: gpui::EntityId::from(n),
            title: format!("t{n}").into(),
            icon,
            subtitle: None,
            status: None,
            last_activity: None,
            cwd: Some(PathBuf::from(root)),
            project_root: None,
            tag: None,
        }
    }

    fn term(n: u64, root: &str) -> TabInfo {
        tab(n, root, TabIcon::Kind(Icon::Terminal))
    }

    fn section(rows: &[SectionListing], s: S) -> &SectionListing {
        rows.iter().find(|r| r.section == s).unwrap()
    }

    #[test]
    fn a_project_is_listed_once_across_espacios_and_proyectos() {
        let tabs = [
            term(1, "C:/dev/a"),
            term(2, "C:/dev/b"),
            term(3, "C:/dev/a"),
        ];
        let rows = listing(
            &[S::Spaces, S::Projects, S::Agents],
            GroupBy::Project,
            &tabs,
        );
        let names: Vec<&str> = rows
            .iter()
            .flat_map(|r| r.projects.iter().map(|p| p.name.as_str()))
            .collect();
        assert_eq!(names, ["a", "b"], "each project once");
        assert_eq!(
            section(&rows, S::Spaces).projects[0].tabs,
            2,
            "the counter is its tabs"
        );
        assert!(section(&rows, S::Projects).projects.is_empty());
        // Without the spaces, the projects section lists them itself.
        let alone = listing(&[S::Projects], GroupBy::Project, &tabs);
        assert_eq!(alone[0].projects.len(), 2);
    }

    #[test]
    fn every_tab_is_listed_once_in_the_tab_section() {
        let tabs: Vec<TabInfo> = (1..=9).map(|n| term(n, "C:/dev/a")).collect();
        let rows = listing(&[S::Spaces, S::Agents], GroupBy::Project, &tabs);
        let mut seen: Vec<usize> = section(&rows, S::Agents)
            .tab_groups
            .iter()
            .flat_map(|g| g.tabs.clone())
            .collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..9).collect::<Vec<_>>());
    }

    #[test]
    fn few_tabs_are_flat_and_many_group_by_kind_next_to_project_sections() {
        let few = [
            term(1, "C:/a"),
            tab(2, "C:/a", TabIcon::Brand("claude".into())),
            term(3, "C:/a"),
        ];
        let flat = listing(&[S::Spaces, S::Agents], GroupBy::Project, &few);
        let groups = &section(&flat, S::Agents).tab_groups;
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].label, None, "no header for a short list");

        let many: Vec<TabInfo> = (1..=7)
            .map(|n| {
                if n % 2 == 0 {
                    tab(n, "C:/a", TabIcon::Kind(Icon::Files))
                } else {
                    term(n, "C:/a")
                }
            })
            .collect();
        let rows = listing(&[S::Spaces, S::Agents], GroupBy::Project, &many);
        let labels: Vec<String> = section(&rows, S::Agents)
            .tab_groups
            .iter()
            .map(|g| g.label.as_ref().unwrap().to_string())
            .collect();
        assert_eq!(labels, ["Terminales", "Archivos"]);
        assert_eq!(kind_icon("Archivos"), Some(Icon::Files));
    }

    #[test]
    fn without_a_project_section_the_tabs_keep_their_project_groups() {
        let tabs = [term(1, "C:/dev/a"), term(2, "C:/dev/b")];
        let rows = listing(&[S::Agents], GroupBy::Project, &tabs);
        let labels: Vec<String> = section(&rows, S::Agents)
            .tab_groups
            .iter()
            .map(|g| g.label.as_ref().unwrap().to_string())
            .collect();
        assert_eq!(labels, ["a", "b"]);
    }

    #[test]
    fn the_tab_section_is_called_pestanas() {
        assert_eq!(section_title(S::Agents), "Pestañas");
        let rows = listing(&[S::Agents], GroupBy::None, &[]);
        assert_eq!(rows[0].title, "Pestañas");
    }
}
