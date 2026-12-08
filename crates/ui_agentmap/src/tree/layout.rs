use std::collections::HashSet;

use super::types::{MAX_DEPTH, NodeKey};
use super::Forest;

// ---------------------------------------------------------------------------------------------
// Tree rows
// ---------------------------------------------------------------------------------------------

/// One visible line of the compact tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub node: usize,
    pub depth: usize,
    pub has_children: bool,
    pub collapsed: bool,
}

/// The rows under `root` (itself first) skipping the children of collapsed nodes.
pub fn visible_rows(forest: &Forest, root: usize, collapsed: &HashSet<NodeKey>) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut stack = vec![(root, 0usize)];
    while let Some((n, d)) = stack.pop() {
        let node = &forest.nodes[n];
        let is_collapsed = collapsed.contains(&node.key) && !node.children.is_empty();
        rows.push(Row {
            node: n,
            depth: d,
            has_children: !node.children.is_empty(),
            collapsed: is_collapsed,
        });
        if !is_collapsed && d < MAX_DEPTH {
            for c in node.children.iter().rev() {
                stack.push((*c, d + 1));
            }
        }
        if rows.len() > forest.nodes.len() {
            break;
        }
    }
    rows
}

// ---------------------------------------------------------------------------------------------
// Graph
// ---------------------------------------------------------------------------------------------

/// A node placed on the grid of the graph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub node: usize,
    pub col: usize,
    /// Row coordinate; parents sit at the middle of their children.
    pub row: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphLayout {
    pub placed: Vec<Placed>,
    /// `(parent, child)` as indices into `placed`.
    pub edges: Vec<(usize, usize)>,
    pub cols: usize,
    pub rows: f32,
    /// Project headers (only when the sessions are split by project): each sits on its own strip of
    /// [`BAND_ROWS`] rows above the project's sessions.
    pub bands: Vec<GraphBand>,
}

/// The strip a project header takes in the graph, in card rows.
pub const BAND_ROWS: f32 = 0.6;

/// A project header of the graph and the row it sits on.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphBand {
    pub header: crate::organize::GroupHeader,
    pub row: f32,
}

/// Columns by depth, leaves on consecutive rows, parents centered on their children.
pub fn graph_layout(forest: &Forest, root: usize, collapsed: &HashSet<NodeKey>) -> GraphLayout {
    graph_layout_of(
        forest,
        &[root],
        &|k| collapsed.contains(k),
        None,
        crate::prefs::SortBy::Start,
        forest.now_ms,
    )
}

/// [`graph_layout`] for several orchestrators stacked one under the other, hiding the nodes `keep`
/// rejects (`None`: all) and ordering the siblings by `sort`.
pub fn graph_layout_of(
    forest: &Forest,
    roots: &[usize],
    is_collapsed: &dyn Fn(&NodeKey) -> bool,
    keep: Option<&[bool]>,
    sort: crate::prefs::SortBy,
    now_ms: i64,
) -> GraphLayout {
    layout_sections(
        forest,
        &[(None, roots.to_vec())],
        is_collapsed,
        keep,
        sort,
        now_ms,
    )
}

/// [`graph_layout_of`] with the sessions split in project sections: each one starts with a header
/// strip ([`GraphLayout::bands`]); a folded section keeps only its header.
pub fn graph_layout_sections(
    forest: &Forest,
    sections: &[(crate::organize::GroupHeader, Vec<usize>)],
    is_collapsed: &dyn Fn(&NodeKey) -> bool,
    keep: Option<&[bool]>,
    sort: crate::prefs::SortBy,
    now_ms: i64,
) -> GraphLayout {
    let sections: Vec<(Option<crate::organize::GroupHeader>, Vec<usize>)> = sections
        .iter()
        .map(|(h, r)| (Some(h.clone()), r.clone()))
        .collect();
    layout_sections(forest, &sections, is_collapsed, keep, sort, now_ms)
}

fn layout_sections(
    forest: &Forest,
    sections: &[(Option<crate::organize::GroupHeader>, Vec<usize>)],
    is_collapsed: &dyn Fn(&NodeKey) -> bool,
    keep: Option<&[bool]>,
    sort: crate::prefs::SortBy,
    now_ms: i64,
) -> GraphLayout {
    let mut layout = GraphLayout::default();
    let mut next_leaf = 0.0f32;

    struct Ctx<'a> {
        forest: &'a Forest,
        is_collapsed: &'a dyn Fn(&NodeKey) -> bool,
        keep: Option<&'a [bool]>,
        sort: crate::prefs::SortBy,
        now_ms: i64,
    }

    fn place(
        cx: &Ctx<'_>,
        n: usize,
        col: usize,
        next_leaf: &mut f32,
        layout: &mut GraphLayout,
    ) -> usize {
        let node = &cx.forest.nodes[n];
        let slot = layout.placed.len();
        layout.placed.push(Placed {
            node: n,
            col,
            row: 0.0,
        });
        layout.cols = layout.cols.max(col + 1);
        let kids = crate::organize::ordered_children(cx.forest, n, cx.keep, cx.sort, cx.now_ms);
        let hide = (cx.is_collapsed)(&node.key) || col >= MAX_DEPTH;
        if kids.is_empty() || hide {
            layout.placed[slot].row = *next_leaf;
            *next_leaf += 1.0;
            return slot;
        }
        let slots: Vec<usize> = kids
            .iter()
            .map(|c| place(cx, *c, col + 1, next_leaf, layout))
            .collect();
        for k in &slots {
            layout.edges.push((slot, *k));
        }
        let first = layout.placed[slots[0]].row;
        let last = layout.placed[slots[slots.len() - 1]].row;
        layout.placed[slot].row = (first + last) / 2.0;
        slot
    }

    if forest.nodes.is_empty() {
        return layout;
    }
    let cx = Ctx {
        forest,
        is_collapsed,
        keep,
        sort,
        now_ms,
    };
    for (header, roots) in sections {
        if let Some(h) = header {
            layout.bands.push(GraphBand {
                header: h.clone(),
                row: next_leaf,
            });
            next_leaf += BAND_ROWS;
            if h.collapsed {
                continue;
            }
        }
        for root in roots {
            place(&cx, *root, 0, &mut next_leaf, &mut layout);
        }
    }
    layout.rows = next_leaf;
    layout
}
