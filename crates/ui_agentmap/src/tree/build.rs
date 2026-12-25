use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use chat_core::{ThreadId, ThreadRecord, agent_label};
use ui_kit::AgentMark;

use crate::registry::RunInfo;
use crate::title::{TitleInput, task_title};

use super::types::*;
use super::{Forest, resolve_project};

fn permission_word(mode: &str) -> String {
    match mode {
        "ReadOnly" => "read-only".into(),
        "AcceptEdits" => "accept-edits".into(),
        "Ask" => "ask".into(),
        "Full" => "full".into(),
        other => other.to_ascii_lowercase(),
    }
}

fn mark_for_agent(agent: &str, raw_name: Option<&str>) -> AgentMark {
    if !agent.is_empty() {
        let from_display = AgentMark::from_name(&agent_display(agent));
        if from_display != AgentMark::Unknown {
            return from_display;
        }
    }
    raw_name
        .map(AgentMark::from_name)
        .unwrap_or(AgentMark::Unknown)
}

pub(crate) fn make_node(
    key: NodeKey,
    thread: Option<&ThreadRecord>,
    run: Option<&RunInfo>,
    tab_titles: &HashMap<String, String>,
) -> MapNode {
    let agent_name = run
        .and_then(|r| r.agent.clone())
        .or_else(|| thread.map(|t| agent_label(&t.agent)));
    let agent = agent_name.as_deref().map(agent_id).unwrap_or_default();
    let mark = mark_for_agent(&agent, agent_name.as_deref());
    let result = run.and_then(|r| r.result.as_ref());
    let status = derive_status(run, thread);
    let kind = match &key {
        NodeKey::Tab(_) => NodeKind::Tab,
        NodeKey::Thread(_)
        | NodeKey::External { .. }
        | NodeKey::Team(_)
        | NodeKey::SubAgent { .. } => NodeKind::Thread,
    };
    // A delegated run is named after its task (profile, first meaningful sentence of the prompt),
    // not after the raw first line the harness stored as the thread title; an orchestrator keeps
    // its own title.
    let delegated = run.is_some() || thread.is_some_and(ThreadRecord::is_delegation);
    let title = match (&key, thread) {
        (NodeKey::Thread(_), t) if delegated => task_title(&TitleInput {
            // `prompt` is cut short in the record: the rules in front may leave no task in it
            prompt: run.and_then(|r| {
                let whole = r.final_prompt.as_deref();
                whole
                    .filter(|p| p.contains("=== TASK ===\n"))
                    .or(r.prompt.as_deref())
            }),
            profile: run.and_then(|r| r.profile.as_deref()),
            thread_title: t.map(|t| t.title.as_str()),
            agent: &agent,
        }),
        (_, Some(t)) => t.display_title().to_string(),
        (NodeKey::Tab(id), None) => tab_titles.get(id).cloned().unwrap_or_else(|| {
            if id.is_empty() {
                "Sesión externa".to_string()
            } else {
                "Terminal".to_string()
            }
        }),
        (NodeKey::Thread(id), None) => format!("Hilo {}", id.0),
        (NodeKey::External { pid, .. }, None) => format!("Agente · PID {pid}"),
        (NodeKey::Team(id), None) => format!("Equipo {id}"),
        (NodeKey::SubAgent { .. }, None) => "Subagente".to_string(),
    };
    let files = result
        .map(|r| {
            r.files_changed
                .len()
                .max(r.diff_stat.as_ref().map_or(0, |d| d.files))
        })
        .unwrap_or(0);
    let mut finished_ms = run.and_then(|r| r.finished_ms);
    if finished_ms.is_none() && !status.is_active() && run.is_some() {
        finished_ms = thread.map(|t| t.updated_ms);
    }
    MapNode {
        key,
        kind,
        parent: None,
        children: Vec::new(),
        depth: 0,
        title,
        agent,
        mark,
        model: run
            .and_then(|r| r.model.clone())
            .or_else(|| thread.and_then(|t| t.model.clone())),
        effort: run
            .and_then(|r| r.effort.clone())
            .or_else(|| thread.and_then(|t| t.effort.clone())),
        status,
        started_ms: run
            .and_then(|r| r.started_ms)
            .or_else(|| thread.map(|t| t.created_ms)),
        finished_ms,
        tokens: result.and_then(|r| r.billable_tokens.or(r.total_tokens)),
        cost_usd: result.and_then(|r| r.cost_usd),
        files,
        worktree: run
            .and_then(|r| r.worktree().map(PathBuf::from))
            .or_else(|| thread.and_then(|t| t.worktree_path.clone())),
        project: thread
            .map(|t| t.project_root.clone())
            .or_else(|| run.and_then(|r| r.project_root.clone())),
        launcher: run
            .and_then(|r| r.launcher.clone())
            .or_else(|| thread.and_then(|t| t.link.delegated_by.clone())),
        profile: run.and_then(|r| r.profile.clone()),
        permission: run
            .and_then(|r| r.permission.clone())
            .or_else(|| thread.map(|t| permission_word(&format!("{:?}", t.permission)))),
        run: run.cloned(),
        thread: thread.cloned(),
        team: None,
    }
}

fn make_external_node(ext: &ExternalProc, project_roots: &[PathBuf]) -> MapNode {
    let agent = agent_id(&ext.agent);
    let display = if agent.is_empty() {
        "Agente".to_string()
    } else {
        agent_display(&agent)
    };
    let mark = mark_for_agent(&agent, Some(&ext.agent));
    let status = ext.status();
    MapNode {
        key: ext.key(),
        kind: NodeKind::External(Box::new(ext.clone())),
        parent: None,
        children: Vec::new(),
        depth: 0,
        title: crate::title::external_title(&ext.cmdline_redacted).unwrap_or_else(|| {
            match ext.pid {
                0 => display.clone(),
                pid => format!("{display} · PID {pid}"),
            }
        }),
        agent,
        mark,
        model: ext.model.clone(),
        effort: ext.effort.clone(),
        status,
        started_ms: Some(ext.started_ms),
        finished_ms: ext.ended_ms,
        tokens: None,
        cost_usd: None,
        files: 0,
        worktree: None,
        project: resolve_project(ext.cwd.as_deref(), project_roots),
        launcher: None,
        profile: None,
        permission: None,
        run: None,
        thread: None,
        team: None,
    }
}

/// Cap a session's external processes at [`MAX_EXTERNAL_PER_SESSION`], evicting oldest finished
/// entries first and then oldest running entries.
pub(crate) fn cap_external(procs: &mut Vec<ExternalProc>) {
    if procs.len() <= MAX_EXTERNAL_PER_SESSION {
        return;
    }
    // Sort so evictable entries come first: finished before running, oldest first.
    procs.sort_by_key(|p| {
        let running = p.ended_ms.is_none() && p.exit_code.is_none();
        (running, p.ended_ms.unwrap_or(i64::MAX), p.started_ms, p.pid)
    });
    let drop_n = procs.len() - MAX_EXTERNAL_PER_SESSION;
    procs.drain(0..drop_n);
    procs.sort_by_key(|p| (p.started_ms, p.pid));
}

/// The parent a delegated thread points at, from its link and its run record.
fn parent_key(thread: Option<&ThreadRecord>, run: Option<&RunInfo>, own: ThreadId) -> NodeKey {
    let parent_thread = thread
        .and_then(|t| t.link.parent_thread_id.map(|p| p.0))
        .or_else(|| run.and_then(|r| r.parent_thread_id))
        .filter(|p| *p != own.0);
    if let Some(p) = parent_thread {
        return NodeKey::Thread(ThreadId(p));
    }
    let tab = thread
        .and_then(|t| t.link.parent_tab.clone())
        .or_else(|| run.and_then(|r| r.parent_tab.clone()))
        .unwrap_or_default();
    NodeKey::Tab(tab)
}

struct Builder<'a> {
    nodes: Vec<MapNode>,
    index: HashMap<NodeKey, usize>,
    parents: Vec<Option<NodeKey>>,
    by_thread: &'a HashMap<ThreadId, &'a ThreadRecord>,
    by_run: &'a HashMap<ThreadId, &'a RunInfo>,
    tab_titles: &'a HashMap<String, String>,
    project_roots: Vec<PathBuf>,
}

impl Builder<'_> {
    fn add(&mut self, key: NodeKey, parent: Option<NodeKey>) {
        if self.index.contains_key(&key) {
            return;
        }
        let (thread, run) = match &key {
            NodeKey::Thread(id) => (
                self.by_thread.get(id).copied(),
                self.by_run.get(id).copied(),
            ),
            NodeKey::Tab(_)
            | NodeKey::External { .. }
            | NodeKey::Team(_)
            | NodeKey::SubAgent { .. } => (None, None),
        };
        self.index.insert(key.clone(), self.nodes.len());
        self.nodes
            .push(make_node(key, thread, run, self.tab_titles));
        self.parents.push(parent);
    }

    fn add_external(&mut self, ext: &ExternalProc, parent: NodeKey) {
        let key = ext.key();
        if self.index.contains_key(&key) {
            return;
        }
        self.index.insert(key, self.nodes.len());
        self.nodes
            .push(make_external_node(ext, &self.project_roots));
        self.parents.push(Some(parent));
    }
}

/// Builds the forest from the threads and the registry.
///
/// A *delegation* is a thread whose link says so (`delegated_by` or a parent thread) or that has a
/// registry record. Its parent is the thread that delegated it, else the terminal tab, else the
/// "external session" node. Missing pieces degrade, never fail: a run without a thread becomes a
/// node named after its prompt, a parent thread that is gone becomes a placeholder, a cycle in the
/// links is cut.
pub fn build_forest(input: &ForestInput<'_>) -> Forest {
    let by_thread: HashMap<ThreadId, &ThreadRecord> =
        input.threads.iter().map(|t| (t.id, t)).collect();
    let mut by_run: HashMap<ThreadId, &RunInfo> = HashMap::new();
    for r in input.runs {
        if let Some(id) = r.thread_id {
            by_run.entry(ThreadId(id)).or_insert(r);
        }
    }

    // The delegations, oldest first so the order of the children is the order of delegation.
    let mut delegated: Vec<ThreadId> = input
        .threads
        .iter()
        .filter(|t| t.is_delegation())
        .map(|t| t.id)
        .chain(by_run.keys().copied())
        .collect();
    delegated.sort();
    delegated.dedup();

    // Project roots known to the session: what a process cwd is resolved against.
    let mut project_roots: Vec<PathBuf> = input
        .threads
        .iter()
        .map(|t| t.project_root.clone())
        .chain(input.runs.iter().filter_map(|r| r.project_root.clone()))
        .collect();
    project_roots.sort_by_key(|p| p.to_string_lossy().to_lowercase());
    project_roots
        .dedup_by(|a, b| a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase());

    let mut b = Builder {
        nodes: Vec::new(),
        index: HashMap::new(),
        parents: Vec::new(),
        by_thread: &by_thread,
        by_run: &by_run,
        tab_titles: input.tab_titles,
        project_roots,
    };
    for id in &delegated {
        let parent = parent_key(by_thread.get(id).copied(), by_run.get(id).copied(), *id);
        b.add(NodeKey::Thread(*id), Some(parent));
    }
    // External (non-harness) agent processes attached under their parent thread or tab.
    let mut ext_parents: Vec<&NodeKey> = input
        .external
        .iter()
        .filter(|(_, procs)| !procs.is_empty())
        .map(|(k, _)| k)
        .collect();
    ext_parents.sort_by_key(|k| match k {
        NodeKey::Thread(t) => (0u8, t.0, String::new()),
        NodeKey::Tab(s) => (1u8, 0, s.clone()),
        NodeKey::External { pid, started_ms } => (2u8, *started_ms, pid.to_string()),
        NodeKey::Team(s) => (3u8, 0, s.clone()),
        NodeKey::SubAgent { thread, id } => (4u8, thread.0, id.clone()),
    });
    for parent in ext_parents {
        let mut procs = input.external[parent].clone();
        cap_external(&mut procs);
        for ext in &procs {
            b.add_external(ext, parent.clone());
        }
    }
    // Parents that are not delegations themselves are orchestrators (no parent of their own).
    let parent_keys: Vec<NodeKey> = b.parents.iter().flatten().cloned().collect();
    for key in parent_keys.into_iter().chain(input.wanted.cloned()) {
        b.add(key, None);
    }
    let Builder {
        mut nodes,
        index,
        parents,
        ..
    } = b;

    // Link, cutting cycles: a chain longer than the node count loops.
    let parent_idx: Vec<Option<usize>> = parents
        .iter()
        .enumerate()
        .map(|(i, p)| {
            p.as_ref()
                .and_then(|k| index.get(k).copied())
                .filter(|pi| *pi != i)
        })
        .collect();
    let mut fixed = parent_idx;
    for start in 0..nodes.len() {
        let mut seen = HashSet::from([start]);
        let mut cur = start;
        while let Some(p) = fixed[cur] {
            if !seen.insert(p) {
                fixed[cur] = None;
                break;
            }
            cur = p;
        }
    }
    for (i, p) in fixed.iter().enumerate() {
        nodes[i].parent = *p;
        if let Some(p) = p {
            nodes[*p].children.push(i);
        }
    }
    for i in 0..nodes.len() {
        let mut kids = std::mem::take(&mut nodes[i].children);
        kids.sort_by_key(|k| (nodes[*k].started_ms.unwrap_or(i64::MAX), *k));
        nodes[i].children = kids;
    }
    let mut roots: Vec<usize> = (0..nodes.len())
        .filter(|i| nodes[*i].parent.is_none())
        .collect();
    // depth by walking down from the roots
    let mut stack: Vec<(usize, usize)> = roots.iter().map(|r| (*r, 0)).collect();
    while let Some((n, d)) = stack.pop() {
        nodes[n].depth = d;
        if d < MAX_DEPTH {
            for c in nodes[n].children.clone() {
                stack.push((c, d + 1));
            }
        }
    }
    let mut forest = Forest {
        nodes,
        roots: Vec::new(),
        now_ms: input.now_ms,
        index,
    };
    // newest activity first
    roots.sort_by_key(|r| std::cmp::Reverse(forest.last_activity(*r)));
    forest.roots = roots;
    forest
}
