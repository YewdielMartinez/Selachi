use std::collections::HashMap;

use crate::prefs::{GroupBy, MapPrefs};
use crate::tree::{Bar, Forest, GraphLayout, NodeKey, Timeline, timeline_of};

use super::filter::{Query, cleanup_mask, node_matches, scope_nodes_in};
use super::group::{GroupHeader, group_nodes, header_of};
use super::group_collapse_id;

/// What the map shows: one orchestrator or all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Root(usize),
    All,
}

impl Scope {
    pub fn roots(self, forest: &Forest) -> Vec<usize> {
        match self {
            Scope::Root(r) if r < forest.nodes.len() => vec![r],
            Scope::Root(_) => Vec::new(),
            Scope::All => forest.roots.clone(),
        }
    }
}

/// A line of the timeline.
#[derive(Clone, Debug, PartialEq)]
pub enum LaneRow {
    Lane(GroupHeader),
    Bar(Bar),
}

/// The timeline with one lane per agent: header (agent, count, running) and the runs of that agent
/// in the order of `prefs.sort`. The time axis covers every filtered run, collapsed lanes included.
pub fn timeline_lanes(
    forest: &Forest,
    scope: Scope,
    prefs: &MapPrefs,
    q: &Query<'_>,
) -> (Timeline, Vec<LaneRow>) {
    let clean = cleanup_mask(forest, q);
    let nodes: Vec<usize> = scope_nodes_in(forest, scope, q.project.as_ref())
        .into_iter()
        .filter(|n| node_matches(&forest.nodes[*n], q))
        .filter(|n| clean.as_ref().is_none_or(|c| c[*n]))
        .collect();
    let tl = timeline_of(forest, &nodes, q.now_ms);
    let bar_of: HashMap<usize, Bar> = tl.bars.iter().map(|b| (b.node, *b)).collect();
    let with_bar: Vec<usize> = nodes
        .into_iter()
        .filter(|n| bar_of.contains_key(n))
        .collect();
    let mut rows = Vec::new();
    for (key, label, members) in
        group_nodes(forest, &with_bar, GroupBy::Agent, prefs.sort, q.now_ms)
    {
        let id = group_collapse_id("lane", &key);
        let collapsed = prefs.is_collapsed(&id);
        let mark = members.first().map(|n| forest.nodes[*n].mark);
        rows.push(LaneRow::Lane(header_of(
            forest, id, label, &members, collapsed, mark,
        )));
        if !collapsed {
            rows.extend(
                members
                    .iter()
                    .filter_map(|n| bar_of.get(n).copied())
                    .map(LaneRow::Bar),
            );
        }
    }
    (tl, rows)
}

/// A direction of the keyboard navigation in the graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// To the parent.
    Left,
    /// To the first child.
    Right,
    /// To the previous sibling in the column.
    Up,
    Down,
}

/// The node reached from `from` (`None`: from nothing, the first one) going `dir` in `layout`.
pub fn nav_target(
    forest: &Forest,
    layout: &GraphLayout,
    from: Option<&NodeKey>,
    dir: Dir,
) -> Option<usize> {
    let Some(from) = from else {
        return layout.placed.first().map(|p| p.node);
    };
    let slot = layout
        .placed
        .iter()
        .position(|p| &forest.nodes[p.node].key == from)?;
    let cur = layout.placed[slot];
    match dir {
        Dir::Left => layout
            .edges
            .iter()
            .find(|(_, c)| *c == slot)
            .map(|(p, _)| layout.placed[*p].node),
        Dir::Right => layout
            .edges
            .iter()
            .filter(|(p, _)| *p == slot)
            .map(|(_, c)| layout.placed[*c])
            .min_by(|a, b| a.row.total_cmp(&b.row))
            .map(|p| p.node),
        Dir::Up | Dir::Down => {
            let same_col = layout.placed.iter().filter(|p| p.col == cur.col);
            if dir == Dir::Up {
                same_col
                    .filter(|p| p.row < cur.row)
                    .max_by(|a, b| a.row.total_cmp(&b.row))
                    .map(|p| p.node)
            } else {
                same_col
                    .filter(|p| p.row > cur.row)
                    .min_by(|a, b| a.row.total_cmp(&b.row))
                    .map(|p| p.node)
            }
        }
    }
}
