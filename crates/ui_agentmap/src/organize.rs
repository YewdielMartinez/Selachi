//! How the map organizes the forest for the eye: which nodes are shown (status filter, search,
//! «Ocultar terminados de hace más de X»), in which order (start, recent, duration) and grouped by
//! what (parent, agent, status, project). Also the timeline lanes (one per agent) and the keyboard
//! navigation of the graph. Pure: everything is unit-tested without a window.
use crate::tree::NodeKey;

/// The collapse id of a node in [`MapPrefs::collapsed`].
pub fn node_collapse_id(key: &NodeKey) -> String {
    format!("n:{}", key.id_string())
}

/// The collapse id of a group.
pub fn group_collapse_id(prefix: &str, key: &str) -> String {
    format!("g:{prefix}:{key}")
}

mod filter;
mod group;
mod nav;

pub use filter::{
    Query, cleanup_mask, combine_masks, filter_counts, filter_counts_in, keep_flags, node_matches,
    other_project_count, roots_in_project, scope_nodes, scope_nodes_in, scope_totals,
    scope_totals_in,
};
pub use group::{GroupHeader, ListRow, list_rows, project_groups, project_sections};
pub(crate) use group::ordered_children;
pub use nav::{Dir, LaneRow, Scope, nav_target, timeline_lanes};

#[cfg(test)]
mod tests;
