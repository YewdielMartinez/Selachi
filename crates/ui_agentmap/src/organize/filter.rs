use crate::fmt;
use crate::prefs::StatusFilter;
use crate::tree::{
    Forest, MAX_DEPTH, MapNode, NodeKey, NodeStatus, ProjectFilter, Totals, agent_display,
};

use super::nav::Scope;

/// The filters in force (status chip, search box, hide old, cleanup).
#[derive(Clone, Debug)]
pub struct Query<'a> {
    pub filter: StatusFilter,
    pub text: &'a str,
    /// Hide finished nodes that ended more than this long ago.
    pub hide_older_ms: Option<i64>,
    /// Grace of the «Limpiar terminados» cleanup (`None` = never auto-clean).
    pub grace_ms: Option<i64>,
    /// Show finished subagents again (the cleanup hides them by default).
    pub show_terminated: bool,
    /// Nodes the user asked to remove right away.
    pub cleaned: &'a std::collections::HashSet<NodeKey>,
    /// The node whose inspector is open: the cleanup never hides it.
    pub selected: Option<&'a NodeKey>,
    pub now_ms: i64,
    /// Only the agents of this project (`None` = every project).
    pub project: Option<ProjectFilter>,
}

impl Query<'_> {
    /// Something narrows the list.
    pub fn is_active(&self) -> bool {
        self.filter != StatusFilter::All
            || !self.text.trim().is_empty()
            || self.hide_older_ms.is_some()
            || self.project.is_some()
    }

    /// The cleanup hides `node` (a finished delegation past its grace, or explicitly cleaned) unless
    /// it is protected (selected, or has unapplied changes) or «Mostrar terminados» is on.
    pub fn cleanup_hides(&self, node: &MapNode) -> bool {
        // «Terminados» / «Fallidos» are an explicit request to see exactly those.
        let asked = matches!(self.filter, StatusFilter::Done | StatusFilter::Failed);
        if self.show_terminated || asked || !node.status.is_terminated() {
            return false;
        }
        if self.selected.is_some_and(|s| *s == node.key) {
            return false;
        }
        if node.has_pending_changes() {
            return false;
        }
        if self.cleaned.contains(&node.key) {
            return true;
        }
        match (self.grace_ms, node.finished_ms.or(node.started_ms)) {
            (Some(g), Some(fin)) => self.now_ms - fin >= g,
            _ => false,
        }
    }
}

/// Whether the cleanup could hide anything right now (used to decide if the mask is worth building).
fn cleanup_relevant(q: &Query<'_>) -> bool {
    q.grace_ms.is_some() || !q.cleaned.is_empty() || q.show_terminated
}

/// Whether a delegation (a non-root node) passes the filters.
pub fn node_matches(node: &MapNode, q: &Query<'_>) -> bool {
    if q.project.as_ref().is_some_and(|p| !p.matches(node)) {
        return false;
    }
    let by_status = match q.filter {
        StatusFilter::All => true,
        StatusFilter::Running => node.status.is_active(),
        StatusFilter::Failed => node.status.is_failure(),
        StatusFilter::Done => matches!(
            node.status,
            NodeStatus::Done | NodeStatus::Cancelled | NodeStatus::Interrupted
        ),
        StatusFilter::External => node.is_external(),
    };
    if !by_status {
        return false;
    }
    if let Some(max_age) = q.hide_older_ms
        && !node.status.is_active()
        && let Some(end) = node.finished_ms.or(node.started_ms)
        && q.now_ms - end > max_age
    {
        return false;
    }
    let text = q.text.trim();
    if text.is_empty() {
        return true;
    }
    let hay = haystack(node);
    text.to_lowercase()
        .split_whitespace()
        .all(|term| hay.contains(term))
}

/// Everything the search box looks at, lowercased.
fn haystack(node: &MapNode) -> String {
    let mut s = String::new();
    let mut add = |t: &str| {
        s.push_str(t);
        s.push('\n');
    };
    add(&node.title);
    add(&node.agent);
    add(&agent_display(&node.agent));
    for part in [&node.model, &node.effort, &node.profile, &node.launcher]
        .into_iter()
        .flatten()
    {
        add(part);
    }
    for p in [&node.project, &node.worktree].into_iter().flatten() {
        add(&fmt::leaf(p));
    }
    add(node.status.label());
    if let Some(run) = &node.run
        && let Some(prompt) = &run.prompt
    {
        add(prompt);
    }
    if let Some(ext) = node.external() {
        add(&ext.cmdline_redacted);
    }
    s.to_lowercase()
}

/// Per node: it passes the filters or one of its descendants does. `None` when nothing is filtered.
pub fn keep_flags(forest: &Forest, roots: &[usize], q: &Query<'_>) -> Option<Vec<bool>> {
    if !q.is_active() {
        return None;
    }
    fn mark(forest: &Forest, n: usize, depth: usize, q: &Query<'_>, keep: &mut [bool]) -> bool {
        let node = &forest.nodes[n];
        let mut any = false;
        if depth < MAX_DEPTH {
            for c in &node.children {
                any |= mark(forest, *c, depth + 1, q, keep);
            }
        }
        let own = !node.is_root() && node_matches(node, q);
        keep[n] = own || any;
        keep[n]
    }
    let mut keep = vec![false; forest.nodes.len()];
    for r in roots {
        mark(forest, *r, 0, q, &mut keep);
    }
    Some(keep)
}

/// Which nodes the cleanup hides (finished delegations past their grace, or explicitly cleaned).
/// Roots are never hidden, and neither is a finished node that still has something visible below
/// it (a running or protected child): hiding it would hide that too. `None` when nothing is hidden.
pub fn cleanup_mask(forest: &Forest, q: &Query<'_>) -> Option<Vec<bool>> {
    if !cleanup_relevant(q) {
        return None;
    }
    let n = forest.nodes.len();
    let mut hidden: Vec<bool> = forest
        .nodes
        .iter()
        .map(|node| !node.is_root() && q.cleanup_hides(node))
        .collect();
    if !hidden.iter().any(|h| *h) {
        return None;
    }
    // deepest first: a node stays hidden only if all of its children are
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|i| std::cmp::Reverse(forest.nodes[*i].depth));
    for i in order {
        if hidden[i] && forest.nodes[i].children.iter().any(|c| !hidden[*c]) {
            hidden[i] = false;
        }
    }
    let mask: Vec<bool> = hidden.into_iter().map(|h| !h).collect();
    mask.iter().any(|m| !*m).then_some(mask)
}

/// Combines the user-filter mask and the cleanup mask into one.
pub fn combine_masks(keep: Option<Vec<bool>>, clean: Option<Vec<bool>>) -> Option<Vec<bool>> {
    match (keep, clean) {
        (None, None) => None,
        (Some(k), None) => Some(k),
        (None, Some(c)) => Some(c),
        (Some(k), Some(c)) => Some(k.into_iter().zip(c).map(|(a, b)| a && b).collect()),
    }
}

/// The roots of `scope` whose own project passes `project`.
pub fn roots_in_project(
    forest: &Forest,
    roots: &[usize],
    project: Option<&ProjectFilter>,
) -> Vec<usize> {
    roots
        .iter()
        .copied()
        .filter(|r| project.is_none_or(|p| p.matches(&forest.nodes[*r])))
        .collect()
}

/// Every delegation (non-root node) under the scope.
pub fn scope_nodes(forest: &Forest, scope: Scope) -> Vec<usize> {
    scope_nodes_in(forest, scope, None)
}

/// [`scope_nodes`] restricted to the agents of `project` (roots of other projects and their
/// subtrees are left out).
pub fn scope_nodes_in(
    forest: &Forest,
    scope: Scope,
    project: Option<&ProjectFilter>,
) -> Vec<usize> {
    let mut out = Vec::new();
    for r in roots_in_project(forest, &scope.roots(forest), project) {
        out.extend(
            forest
                .subtree(r)
                .into_iter()
                .filter(|n| *n != r)
                .filter(|n| project.is_none_or(|p| p.matches(&forest.nodes[*n]))),
        );
    }
    out
}

/// Totals over the scope (the header's summary).
pub fn scope_totals(forest: &Forest, scope: Scope) -> Totals {
    scope_totals_in(forest, scope, None)
}

/// [`scope_totals`] restricted to the agents of `project`.
pub fn scope_totals_in(forest: &Forest, scope: Scope, project: Option<&ProjectFilter>) -> Totals {
    let mut t = Totals::default();
    for r in roots_in_project(forest, &scope.roots(forest), project) {
        let x = forest.totals_in(r, project);
        t.runs += x.runs;
        t.external += x.external;
        t.running += x.running;
        t.waiting += x.waiting;
        t.failed += x.failed;
        t.tokens += x.tokens;
        t.cost_usd += x.cost_usd;
        t.files += x.files;
    }
    t
}

/// How many delegations each chip would show, in [`StatusFilter::ALL`] order.
pub fn filter_counts(forest: &Forest, scope: Scope) -> [usize; 5] {
    filter_counts_in(forest, scope, None)
}

/// [`filter_counts`] restricted to the agents of `project`.
pub fn filter_counts_in(
    forest: &Forest,
    scope: Scope,
    project: Option<&ProjectFilter>,
) -> [usize; 5] {
    let mut c = [0usize; 5];
    for n in scope_nodes_in(forest, scope, project) {
        let node = &forest.nodes[n];
        c[0] += 1;
        if node.status.is_active() {
            c[1] += 1;
        }
        if node.status.is_failure() {
            c[2] += 1;
        }
        if matches!(
            node.status,
            NodeStatus::Done | NodeStatus::Cancelled | NodeStatus::Interrupted
        ) {
            c[3] += 1;
        }
        if node.is_external() {
            c[4] += 1;
        }
    }
    c
}

/// How many agents live outside `project` (what the empty state offers to reveal).
pub fn other_project_count(forest: &Forest, project: &ProjectFilter) -> usize {
    forest
        .nodes
        .iter()
        .filter(|n| !n.is_root() && !project.matches(n))
        .count()
}
