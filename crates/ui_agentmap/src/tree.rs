//! The pure part of the map: turning chat threads (with their delegation links) and the harness
//! run registry into a forest of orchestrators -> delegations, and the layouts drawn from it
//! (tree rows, graph columns, timeline bars). No gpui here: everything is unit-tested.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Every orchestrator of the session with its delegations.
#[derive(Clone, Debug, Default)]
pub struct Forest {
    pub nodes: Vec<MapNode>,
    /// Indices of the nodes without parent.
    pub roots: Vec<usize>,
    pub now_ms: i64,
    pub(crate) index: HashMap<NodeKey, usize>,
}

impl Forest {
    /// Gives the terminal tabs (which have no thread) the project they live in, so the map can group
    /// them by project like the chat sessions. `tab id -> project folder`; tabs already holding a
    /// project are left alone.
    pub fn apply_tab_projects(&mut self, projects: &HashMap<String, PathBuf>) {
        if projects.is_empty() {
            return;
        }
        for node in &mut self.nodes {
            if let NodeKey::Tab(id) = &node.key
                && node.project.is_none()
            {
                node.project = projects.get(id).cloned();
            }
        }
    }

    pub fn index_of(&self, key: &NodeKey) -> Option<usize> {
        self.index.get(key).copied()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Node and descendants, preorder.
    pub fn subtree(&self, root: usize) -> Vec<usize> {
        let mut out = Vec::new();
        if root >= self.nodes.len() {
            return out;
        }
        let mut stack = vec![(root, 0usize)];
        while let Some((n, d)) = stack.pop() {
            if out.len() > self.nodes.len() {
                break;
            }
            out.push(n);
            if d < MAX_DEPTH {
                for c in self.nodes[n].children.iter().rev() {
                    stack.push((*c, d + 1));
                }
            }
        }
        out
    }

    /// The orchestrator a node belongs to.
    pub fn root_of(&self, mut node: usize) -> usize {
        for _ in 0..=MAX_DEPTH + 1 {
            match self.nodes[node].parent {
                Some(p) => node = p,
                None => break,
            }
        }
        node
    }

    /// Latest timestamp inside a subtree (start, finish) or 0.
    pub fn last_activity(&self, root: usize) -> i64 {
        self.subtree(root)
            .into_iter()
            .flat_map(|n| {
                let n = &self.nodes[n];
                [
                    n.started_ms,
                    n.finished_ms,
                    n.thread.as_ref().map(|t| t.updated_ms),
                ]
            })
            .flatten()
            .max()
            .unwrap_or(0)
    }

    /// Whether some node of the subtree is in flight.
    pub fn has_active(&self, root: usize) -> bool {
        self.subtree(root)
            .into_iter()
            .any(|n| self.nodes[n].status.is_active())
    }

    /// The orchestrator the map opens on: one with work in flight (the newest), else the newest.
    pub fn default_root(&self) -> Option<usize> {
        self.roots
            .iter()
            .copied()
            .find(|r| self.has_active(*r))
            .or_else(|| self.roots.first().copied())
    }

    pub fn totals(&self, root: usize) -> Totals {
        self.totals_in(root, None)
    }

    /// [`Self::totals`] restricted to the nodes that pass `project` (roots themselves are kept:
    /// they are the session being summarized).
    pub fn totals_in(&self, root: usize, project: Option<&ProjectFilter>) -> Totals {
        let mut t = Totals::default();
        for n in self.subtree(root) {
            let node = &self.nodes[n];
            if n != root && project.is_some_and(|p| !p.matches(node)) {
                continue;
            }
            // a team group and the roles that never ran are not runs: their real runs are counted
            let counts = matches!(
                node.kind,
                NodeKind::Thread | NodeKind::Tab | NodeKind::External(_)
            );
            if n != root && counts {
                if node.is_external() {
                    t.external += 1;
                } else {
                    t.runs += 1;
                }
                match node.status {
                    NodeStatus::Running => t.running += 1,
                    NodeStatus::Waiting => t.waiting += 1,
                    s if s.is_failure() => t.failed += 1,
                    _ => {}
                }
            }
            // a team group repeats what its roles already add up to
            if !matches!(node.kind, NodeKind::Team(_)) {
                t.tokens += node.tokens.unwrap_or(0);
                t.cost_usd += node.cost_usd.unwrap_or(0.0);
                t.files += node.files;
            }
        }
        t
    }
}

/// Normalized key of a project folder (`C:\Repo` and `c:/repo` are the same project); empty for
/// "Sin proyecto".
pub fn project_key(path: Option<&Path>) -> String {
    path.map(|p| p.to_string_lossy().replace('\\', "/").to_lowercase())
        .unwrap_or_default()
}

/// Label of a project folder (`Sin proyecto` when there is none).
pub fn project_label(path: Option<&Path>) -> String {
    path.map(crate::fmt::leaf)
        .unwrap_or_else(|| "Sin proyecto".to_string())
}

/// The project a node belongs to: its project folder, else its worktree.
pub fn node_project(node: &MapNode) -> Option<&Path> {
    node.project.as_deref().or(node.worktree.as_deref())
}

/// Filter of the map by the project of the active tab. The key is normalized; the label is what
/// the empty state shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectFilter {
    pub key: String,
    pub label: String,
}

impl ProjectFilter {
    pub fn new(active: Option<&Path>) -> Self {
        Self {
            key: project_key(active),
            label: project_label(active),
        }
    }

    /// Whether a node belongs to this project ("Sin proyecto" included).
    pub fn matches(&self, node: &MapNode) -> bool {
        project_key(node_project(node)) == self.key
    }
}

/// The project a folder belongs to: the deepest project root among `roots` that contains `cwd`
/// (path-aware, case-insensitive on Windows). Without a containing root it falls back to `cwd`.
pub fn resolve_project(cwd: Option<&Path>, roots: &[PathBuf]) -> Option<PathBuf> {
    let cwd = cwd?;
    let mut best: Option<&PathBuf> = None;
    for r in roots {
        if path_contains(r, cwd)
            && best.is_none_or(|b| r.components().count() > b.components().count())
        {
            best = Some(r);
        }
    }
    Some(best.cloned().unwrap_or_else(|| cwd.to_path_buf()))
}

/// Case-insensitive, component-aware containment (`C:\repo` contains `C:\repo\src\a`).
fn path_contains(root: &Path, path: &Path) -> bool {
    let r = root.to_string_lossy().replace('\\', "/").to_lowercase();
    let p = path.to_string_lossy().replace('\\', "/").to_lowercase();
    let r = r.trim_end_matches('/');
    p == r || p.strip_prefix(r).is_some_and(|rest| rest.starts_with('/'))
}

mod build;
mod layout;
mod timeline;
mod types;

pub use build::build_forest;
pub(crate) use build::{cap_external, make_node};
pub use layout::{
    BAND_ROWS, GraphLayout, Placed, Row, graph_layout, graph_layout_of, graph_layout_sections,
    visible_rows,
};
pub use timeline::{Bar, Timeline, timeline, timeline_of};
pub use types::{
    ExternalMeta, ExternalProc, ForestInput, MAX_DEPTH, MAX_EXTERNAL_PER_SESSION, MapNode, NodeKey,
    NodeKind, NodeStatus, Totals, agent_display, agent_id, derive_status,
};

#[cfg(test)]
mod tests;
