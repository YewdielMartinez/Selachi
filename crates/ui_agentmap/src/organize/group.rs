use std::collections::HashMap;

use ui_kit::AgentMark;

use crate::fmt;
use crate::prefs::{GroupBy, MapPrefs, SortBy};
use crate::tree::{Forest, MAX_DEPTH, MapNode, NodeStatus, Row, agent_display};

use super::filter::{
    Query, cleanup_mask, combine_masks, keep_flags, node_matches, roots_in_project, scope_nodes_in,
};
use super::nav::Scope;
use super::{group_collapse_id, node_collapse_id};

fn sort_nodes(forest: &Forest, v: &mut [usize], sort: SortBy, now_ms: i64) {
    let n = |i: usize| &forest.nodes[i];
    match sort {
        SortBy::Start => v.sort_by_key(|i| (n(*i).started_ms.unwrap_or(i64::MAX), *i)),
        SortBy::Recent => {
            v.sort_by_key(|i| (std::cmp::Reverse(n(*i).started_ms.unwrap_or(i64::MIN)), *i))
        }
        SortBy::Duration => v.sort_by_key(|i| {
            (
                std::cmp::Reverse(n(*i).duration_ms(now_ms).unwrap_or(-1)),
                *i,
            )
        }),
    }
}

/// The children of `n` that survive `keep`, in the order of `sort`.
pub(crate) fn ordered_children(
    forest: &Forest,
    n: usize,
    keep: Option<&[bool]>,
    sort: SortBy,
    now_ms: i64,
) -> Vec<usize> {
    let mut v: Vec<usize> = forest.nodes[n]
        .children
        .iter()
        .copied()
        .filter(|c| keep.is_none_or(|k| k[*c]))
        .collect();
    sort_nodes(forest, &mut v, sort, now_ms);
    v
}

/// The header of a group of rows (tree sections, timeline lanes).
#[derive(Clone, Debug, PartialEq)]
pub struct GroupHeader {
    /// Its id in [`MapPrefs::collapsed`].
    pub id: String,
    pub label: String,
    pub count: usize,
    pub running: usize,
    pub failed: usize,
    pub collapsed: bool,
    /// The agent's mark when the group is an agent.
    pub mark: Option<AgentMark>,
}

/// A line of the list: a group header or a node.
#[derive(Clone, Debug, PartialEq)]
pub enum ListRow {
    Group(GroupHeader),
    Node(Row),
}

impl ListRow {
    pub fn node(&self) -> Option<usize> {
        match self {
            ListRow::Node(r) => Some(r.node),
            ListRow::Group(_) => None,
        }
    }
}

fn status_bucket(s: NodeStatus) -> (u8, &'static str, &'static str) {
    if s.is_active() {
        (0, "running", "En marcha")
    } else if s.is_failure() {
        (1, "failed", "Fallidos")
    } else if s == NodeStatus::Done {
        (2, "done", "Terminados")
    } else if s == NodeStatus::Interrupted {
        (3, "interrupted", "Interrumpidas")
    } else {
        (3, "other", "Cancelados")
    }
}

fn project_key(node: &MapNode) -> (String, String) {
    match node.project.as_deref().or(node.worktree.as_deref()) {
        Some(p) => (
            p.to_string_lossy().replace('\\', "/").to_lowercase(),
            fmt::leaf(p),
        ),
        None => (String::new(), "Sin proyecto".to_string()),
    }
}

fn agent_key(node: &MapNode) -> (String, String) {
    if node.agent.is_empty() {
        ("?".to_string(), "Sin agente".to_string())
    } else {
        (node.agent.clone(), agent_display(&node.agent))
    }
}

pub(super) fn header_of(
    forest: &Forest,
    id: String,
    label: String,
    nodes: &[usize],
    collapsed: bool,
    mark: Option<AgentMark>,
) -> GroupHeader {
    GroupHeader {
        id,
        label,
        count: nodes.len(),
        running: nodes
            .iter()
            .filter(|n| forest.nodes[**n].status.is_active())
            .count(),
        failed: nodes
            .iter()
            .filter(|n| forest.nodes[**n].status.is_failure())
            .count(),
        collapsed,
        mark,
    }
}

/// Roots (sessions) grouped by their project, ordered for display ("Sin proyecto" last).
pub fn project_groups(forest: &Forest, roots: &[usize]) -> Vec<(String, String, Vec<usize>)> {
    let mut map: HashMap<String, (String, Vec<usize>)> = HashMap::new();
    for r in roots {
        let (k, l) = project_key(&forest.nodes[*r]);
        map.entry(k).or_insert_with(|| (l, Vec::new())).1.push(*r);
    }
    let mut v: Vec<(String, String, Vec<usize>)> = map
        .into_iter()
        .map(|(k, (l, members))| (k, l, members))
        .collect();
    let active = |members: &[usize]| members.iter().filter(|r| forest.has_active(**r)).count();
    v.sort_by(|a, b| {
        (a.1 == "Sin proyecto")
            .cmp(&(b.1 == "Sin proyecto"))
            .then_with(|| active(&b.2).cmp(&active(&a.2)))
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    v
}

/// The sessions split by project when there is more than one project to tell apart: one section
/// per project (header + the sessions the mask lets through, empty projects left out). `None` when
/// everything lives in one project, or while searching (the results are a flat list).
pub fn project_sections(
    forest: &Forest,
    roots: &[usize],
    mask: Option<&[bool]>,
    prefs: &MapPrefs,
    searching: bool,
) -> Option<Vec<(GroupHeader, Vec<usize>)>> {
    let groups = project_groups(forest, roots);
    if groups.len() < 2 || searching {
        return None;
    }
    let mut out = Vec::new();
    for (key, label, members) in groups {
        let id = group_collapse_id("project", &key);
        let collapsed = prefs.is_collapsed(&id);
        let visible: Vec<usize> = members
            .into_iter()
            .filter(|r| mask.is_none_or(|k| k[*r]))
            .collect();
        if visible.is_empty() {
            continue;
        }
        let header = project_header(forest, id, label, &visible, mask, collapsed);
        out.push((header, visible));
    }
    Some(out)
}

/// The header of a project group: how many subagents (and running / failed) it holds, respecting
/// the filter/cleanup mask.
fn project_header(
    forest: &Forest,
    id: String,
    label: String,
    roots: &[usize],
    mask: Option<&[bool]>,
    collapsed: bool,
) -> GroupHeader {
    let mut count = 0;
    let mut running = 0;
    let mut failed = 0;
    for r in roots {
        for n in forest.subtree(*r).into_iter().filter(|n| *n != *r) {
            if mask.is_some_and(|k| !k[n]) {
                continue;
            }
            count += 1;
            match forest.nodes[n].status {
                s if s.is_active() => running += 1,
                s if s.is_failure() => failed += 1,
                _ => {}
            }
        }
    }
    GroupHeader {
        id,
        label,
        count,
        running,
        failed,
        collapsed,
        mark: None,
    }
}

/// Groups `nodes` (already filtered): `(group id, label, order, members)`, ordered for display.
pub(super) fn group_nodes(
    forest: &Forest,
    nodes: &[usize],
    group: GroupBy,
    sort: SortBy,
    now_ms: i64,
) -> Vec<(String, String, Vec<usize>)> {
    let mut map: HashMap<String, (String, u8, Vec<usize>)> = HashMap::new();
    for n in nodes {
        let node = &forest.nodes[*n];
        let (key, label, order) = match group {
            GroupBy::Agent => {
                let (k, l) = agent_key(node);
                (k, l, 0)
            }
            GroupBy::Project => {
                let (k, l) = project_key(node);
                (k, l, 0)
            }
            GroupBy::Status => {
                let (o, k, l) = status_bucket(node.status);
                (k.to_string(), l.to_string(), o)
            }
            GroupBy::Parent => (String::new(), String::new(), 0),
        };
        map.entry(key)
            .or_insert_with(|| (label, order, Vec::new()))
            .2
            .push(*n);
    }
    let mut groups: Vec<(String, String, u8, Vec<usize>)> =
        map.into_iter().map(|(k, (l, o, v))| (k, l, o, v)).collect();
    let active = |v: &[usize]| {
        v.iter()
            .filter(|n| forest.nodes[**n].status.is_active())
            .count()
    };
    groups.sort_by(|a, b| {
        a.2.cmp(&b.2)
            .then_with(|| active(&b.3).cmp(&active(&a.3)))
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    groups
        .into_iter()
        .map(|(k, l, _, mut v)| {
            sort_nodes(forest, &mut v, sort, now_ms);
            (k, l, v)
        })
        .collect()
}

/// The lines of the list view for the current organization.
///
/// * [`GroupBy::Parent`]: the delegation tree (orchestrators with their children). Collapsed nodes
///   hide their children, except while a search text is active (matches must be visible).
/// * Agent / Status / Project: delegations in flat groups, each with a collapsible header.
///
/// With filters active an orchestrator only shows if some delegation under it passes. An empty
/// result means that nothing matches.
pub fn list_rows(forest: &Forest, scope: Scope, prefs: &MapPrefs, q: &Query<'_>) -> Vec<ListRow> {
    let roots = roots_in_project(forest, &scope.roots(forest), q.project.as_ref());
    let mut out = Vec::new();
    if prefs.group == GroupBy::Parent {
        let keep = keep_flags(forest, &roots, q);
        let clean = cleanup_mask(forest, q);
        let mask = combine_masks(keep, clean);
        let ignore_collapse = !q.text.trim().is_empty();
        // Several sessions across projects: a collapsible header per project.
        if let Some(sections) =
            project_sections(forest, &roots, mask.as_deref(), prefs, ignore_collapse)
        {
            for (header, visible) in sections {
                let collapsed = header.collapsed;
                out.push(ListRow::Group(header));
                if !collapsed {
                    for root in visible {
                        push_tree(
                            forest,
                            root,
                            0,
                            mask.as_deref(),
                            prefs,
                            q,
                            ignore_collapse,
                            &mut out,
                        );
                    }
                }
            }
            return out;
        }
        for root in roots {
            if mask.as_ref().is_some_and(|k| !k[root]) {
                continue;
            }
            push_tree(
                forest,
                root,
                0,
                mask.as_deref(),
                prefs,
                q,
                ignore_collapse,
                &mut out,
            );
        }
        return out;
    }
    let clean = cleanup_mask(forest, q);
    let nodes: Vec<usize> = scope_nodes_in(forest, scope, q.project.as_ref())
        .into_iter()
        .filter(|n| node_matches(&forest.nodes[*n], q))
        .filter(|n| clean.as_ref().is_none_or(|c| c[*n]))
        .collect();
    let prefix = prefs.group.id_word();
    for (key, label, members) in group_nodes(forest, &nodes, prefs.group, prefs.sort, q.now_ms) {
        let id = group_collapse_id(prefix, &key);
        let collapsed = prefs.is_collapsed(&id);
        let mark = (prefs.group == GroupBy::Agent)
            .then(|| members.first().map(|n| forest.nodes[*n].mark))
            .flatten();
        out.push(ListRow::Group(header_of(
            forest, id, label, &members, collapsed, mark,
        )));
        if !collapsed {
            out.extend(members.into_iter().map(|n| {
                ListRow::Node(Row {
                    node: n,
                    depth: 1,
                    has_children: false,
                    collapsed: false,
                })
            }));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn push_tree(
    forest: &Forest,
    n: usize,
    depth: usize,
    keep: Option<&[bool]>,
    prefs: &MapPrefs,
    q: &Query<'_>,
    ignore_collapse: bool,
    out: &mut Vec<ListRow>,
) {
    let node = &forest.nodes[n];
    let kids = ordered_children(forest, n, keep, prefs.sort, q.now_ms);
    let collapsed =
        !ignore_collapse && !kids.is_empty() && prefs.is_collapsed(&node_collapse_id(&node.key));
    out.push(ListRow::Node(Row {
        node: n,
        depth,
        has_children: !kids.is_empty(),
        collapsed,
    }));
    if !collapsed && depth < MAX_DEPTH {
        for c in kids {
            push_tree(forest, c, depth + 1, keep, prefs, q, ignore_collapse, out);
        }
    }
}
