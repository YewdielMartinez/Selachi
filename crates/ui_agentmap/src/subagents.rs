//! The Claude sub-agents of a chat (`Task` / `Agent` calls) as map nodes, and the view model of
//! their detail panel.
//!
//! The data lives in `chat_core` (`ThreadState::subagents`, in memory, bounded). The map takes a
//! snapshot of it on every reload and adds it to the forest **after** [`crate::build_forest`], like
//! the teams: [`Forest::apply_subagents`]. Nothing here reads a file or a clock; the host passes
//! `now_ms`, so the elapsed time of a running node is just a render of "now" the live tick asks for.

use std::collections::{HashMap, HashSet};

use chat_core::{SubAgentNode, SubStatus, SubTool, ThreadId, ThreadRecord};
use ui_kit::AgentMark;

use crate::fmt;
use crate::teams::blank;
use crate::tree::{Forest, MAX_DEPTH, NodeKey, NodeKind, NodeStatus, make_node};

/// What a sub-agent's status means for the map.
pub fn node_status(s: SubStatus) -> NodeStatus {
    match s {
        SubStatus::Running => NodeStatus::Running,
        SubStatus::Done => NodeStatus::Done,
        SubStatus::Error => NodeStatus::Failed,
    }
}

/// The map key of the sub-agent `id` of `thread`.
pub fn key_of(thread: ThreadId, id: &str) -> NodeKey {
    NodeKey::SubAgent {
        thread,
        id: id.to_string(),
    }
}

impl Forest {
    /// Hangs the sub-agents of each chat thread under it (nested ones under their parent
    /// sub-agent). A thread with sub-agents that is not in the forest yet becomes an orchestrator
    /// root; `threads` gives it its record (title, project).
    pub fn apply_subagents(
        &mut self,
        subs: &HashMap<ThreadId, Vec<SubAgentNode>>,
        threads: &[ThreadRecord],
        tab_titles: &HashMap<String, String>,
    ) {
        let mut ids: Vec<ThreadId> = subs
            .iter()
            .filter(|(_, l)| !l.is_empty())
            .map(|(t, _)| *t)
            .collect();
        if ids.is_empty() {
            return;
        }
        ids.sort();
        for tid in ids {
            let list = &subs[&tid];
            let tkey = NodeKey::Thread(tid);
            let thread_ix = match self.index.get(&tkey).copied() {
                Some(i) => i,
                None => {
                    let rec = threads.iter().find(|t| t.id == tid);
                    let i = self.nodes.len();
                    self.index.insert(tkey.clone(), i);
                    self.nodes.push(make_node(tkey, rec, None, tab_titles));
                    self.roots.push(i);
                    i
                }
            };
            let project = self.nodes[thread_ix].project.clone();
            // the nodes first, then the links (a child may come before its parent)
            let present: HashSet<&str> = list.iter().map(|n| n.id.as_str()).collect();
            let mut added: Vec<(usize, Option<String>)> = Vec::new();
            for n in list {
                let key = key_of(tid, &n.id);
                if self.index.contains_key(&key) {
                    continue;
                }
                let ix = self.nodes.len();
                let mut node = blank(
                    key.clone(),
                    NodeKind::SubAgent(Box::new(n.clone())),
                    n.title.clone(),
                    node_status(n.status),
                );
                node.agent = "claude".into();
                node.mark = AgentMark::from_name("Claude Code");
                node.model = n.model.clone();
                node.started_ms = Some(n.started_ms);
                node.finished_ms = n.finished_ms;
                node.project = project.clone();
                // the tokens stay in the kind: the thread's own totals already include them
                self.index.insert(key, ix);
                self.nodes.push(node);
                let parent = n
                    .parent
                    .clone()
                    .filter(|p| present.contains(p.as_str()) && *p != n.id);
                added.push((ix, parent));
            }
            for (ix, parent) in added {
                let p = parent
                    .and_then(|p| self.index.get(&key_of(tid, &p)).copied())
                    .filter(|p| !self.creates_loop(*p, ix))
                    .unwrap_or(thread_ix);
                self.nodes[ix].parent = Some(p);
                self.nodes[p].children.push(ix);
            }
            let mut kids = std::mem::take(&mut self.nodes[thread_ix].children);
            let nodes = &self.nodes;
            kids.sort_by_key(|k| (nodes[*k].started_ms.unwrap_or(i64::MAX), *k));
            self.nodes[thread_ix].children = kids;
        }
        // children of sub-agents in start order too
        for i in 0..self.nodes.len() {
            if matches!(self.nodes[i].kind, NodeKind::SubAgent(_)) {
                let mut kids = std::mem::take(&mut self.nodes[i].children);
                let nodes = &self.nodes;
                kids.sort_by_key(|k| (nodes[*k].started_ms.unwrap_or(i64::MAX), *k));
                self.nodes[i].children = kids;
            }
        }
        self.relayout();
    }

    /// Would hanging `node` under `parent` close a loop (`node` is `parent` or one of its ancestors)?
    fn creates_loop(&self, parent: usize, node: usize) -> bool {
        let mut cur = parent;
        for _ in 0..=MAX_DEPTH + 1 {
            if cur == node {
                return true;
            }
            match self.nodes[cur].parent {
                Some(p) => cur = p,
                None => return false,
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Detail view model
// ---------------------------------------------------------------------------

/// Spanish name of a Claude tool for the timeline.
pub fn tool_label(tool: &str) -> String {
    match tool {
        "Read" => "Leer".into(),
        "Edit" | "MultiEdit" => "Editar".into(),
        "NotebookEdit" => "Editar cuaderno".into(),
        "Write" => "Escribir".into(),
        "Bash" | "PowerShell" | "BashOutput" => "Comando".into(),
        "KillShell" => "Detener comando".into(),
        "Grep" => "Buscar".into(),
        "Glob" => "Archivos".into(),
        "WebFetch" => "Web".into(),
        "WebSearch" => "Búsqueda web".into(),
        "Task" | "Agent" => "Subagente".into(),
        "TodoWrite" => "Tareas".into(),
        other => other.to_string(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallState {
    Running,
    Ok,
    Failed,
}

/// One line of the live timeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineRow {
    pub tool: String,
    pub args: String,
    pub result: Option<String>,
    /// `1,2 s`-style duration; the elapsed time so far while the call runs.
    pub duration: String,
    pub state: CallState,
}

/// A nested sub-agent in the detail panel.
#[derive(Clone, Debug, PartialEq)]
pub struct ChildRow {
    pub key: NodeKey,
    pub title: String,
    pub status: NodeStatus,
    pub activity: Option<String>,
}

/// Everything the detail panel of a sub-agent shows, already formatted.
#[derive(Clone, Debug, PartialEq)]
pub struct SubAgentDetail {
    pub title: String,
    pub status: NodeStatus,
    pub status_label: String,
    /// `Explore`, `claude-sonnet-4`: the badges next to the title.
    pub badges: Vec<String>,
    pub elapsed: String,
    pub tokens: Option<String>,
    pub tool_uses: u32,
    /// The line under a running node (`Leyendo src/foo.rs`).
    pub activity: Option<String>,
    pub prompt: String,
    pub prompt_lines: usize,
    pub timeline: Vec<TimelineRow>,
    /// Calls older than the timeline keeps.
    pub dropped: u32,
    pub text: Option<String>,
    pub result: Option<String>,
    pub children: Vec<ChildRow>,
}

/// The badges of a node: its type and its model.
pub fn badges(n: &SubAgentNode) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = n.subagent_type.as_deref().filter(|t| !t.is_empty()) {
        out.push(t.to_string());
    }
    if let Some(m) = n.model.as_deref().filter(|m| !m.is_empty()) {
        out.push(m.to_string());
    }
    out
}

/// What the status of a sub-agent is called.
pub fn status_label(s: SubStatus) -> &'static str {
    match s {
        SubStatus::Running => "En marcha",
        SubStatus::Done => "Terminó",
        SubStatus::Error => "Falló",
    }
}

fn row_of(t: &SubTool, now_ms: i64) -> TimelineRow {
    let (state, ms) = match (t.ok, t.duration_ms()) {
        (None, _) => (CallState::Running, (now_ms - t.started_ms).max(0)),
        (Some(true), d) => (CallState::Ok, d.unwrap_or(0)),
        (Some(false), d) => (CallState::Failed, d.unwrap_or(0)),
    };
    TimelineRow {
        tool: tool_label(&t.tool),
        args: t.args.clone(),
        result: t.result.clone(),
        duration: fmt::duration_ms(ms),
        state,
    }
}

/// The detail of node `ix` of the forest (`None` when it is not a sub-agent).
pub fn subagent_detail(forest: &Forest, ix: usize, now_ms: i64) -> Option<SubAgentDetail> {
    let node = forest.nodes.get(ix)?;
    let n = node.subagent()?;
    let children = node
        .children
        .iter()
        .filter_map(|c| {
            let child = &forest.nodes[*c];
            let s = child.subagent()?;
            Some(ChildRow {
                key: child.key.clone(),
                title: child.title.clone(),
                status: child.status,
                activity: s.activity(),
            })
        })
        .collect();
    let tokens = n.total_tokens();
    Some(SubAgentDetail {
        title: node.title.clone(),
        status: node.status,
        status_label: status_label(n.status).to_string(),
        badges: badges(n),
        elapsed: fmt::duration_ms(n.elapsed_ms(now_ms)),
        tokens: (tokens > 0).then(|| fmt::tokens(tokens)),
        tool_uses: n.tool_uses,
        activity: n.activity(),
        prompt: n.prompt.clone(),
        prompt_lines: n.prompt.lines().count(),
        timeline: n.timeline.iter().map(|t| row_of(t, now_ms)).collect(),
        dropped: n.dropped,
        text: Some(n.text.trim().to_string()).filter(|t| !t.is_empty()),
        result: n.result.clone().filter(|r| !r.trim().is_empty()),
        children,
    })
}

#[cfg(test)]
mod tests {
    use agents_driver::claude::ClaudeParser;
    use chat_core::state::ThreadState;
    use chat_core::{CostPolicy, SubAgents};

    use super::*;
    use crate::tree::{ForestInput, build_forest};

    const FIXTURE: &str =
        include_str!("../../agents_driver/tests/fixtures/claude_subagent_synthetic.jsonl");

    /// The synthetic stream through the real parser and thread state.
    fn subs_after(lines: usize) -> SubAgents {
        let mut st = ThreadState::new(
            ThreadId(7),
            agents_driver::AgentKind::ClaudeCode,
            None,
            std::sync::Arc::new(agents_svc::PricingTable::embedded()),
            CostPolicy::default(),
        );
        let mut p = ClaudeParser::default();
        for (i, l) in FIXTURE.lines().take(lines).enumerate() {
            for ev in p.parse_line(l) {
                st.apply(ev, 1_000 + 100 * i as i64);
            }
        }
        st.subagents
    }

    fn forest_of(subs: &SubAgents) -> Forest {
        let titles = HashMap::new();
        let external = HashMap::new();
        let mut f = build_forest(&ForestInput {
            threads: &[],
            runs: &[],
            wanted: None,
            now_ms: 5_000,
            tab_titles: &titles,
            external: &external,
        });
        let map = HashMap::from([(ThreadId(7), subs.nodes().to_vec())]);
        f.apply_subagents(&map, &[], &titles);
        f
    }

    #[test]
    fn subagents_hang_from_their_thread_and_nest() {
        let f = forest_of(&subs_after(6));
        let root = f.index_of(&NodeKey::Thread(ThreadId(7))).unwrap();
        assert_eq!(f.roots, vec![root], "a chat with sub-agents is an orchestrator root");
        let a = f.index_of(&key_of(ThreadId(7), "toolu_task1")).unwrap();
        let b = f.index_of(&key_of(ThreadId(7), "toolu_task2")).unwrap();
        assert_eq!(f.nodes[root].children, vec![a]);
        assert_eq!(f.nodes[a].children, vec![b]);
        assert_eq!((f.nodes[a].depth, f.nodes[b].depth), (1, 2));
        assert_eq!(f.nodes[a].title, "Revisar el parser");
        assert_eq!(f.nodes[a].status, NodeStatus::Running);
        assert_eq!(f.nodes[a].model.as_deref(), Some("claude-sonnet-4"));
        assert!(f.has_active(root));
        // sub-agent tokens are not added to the session totals
        assert_eq!(f.totals(root).tokens, 0);
        assert_eq!(f.totals(root).runs, 0);
    }

    #[test]
    fn applying_twice_does_not_duplicate() {
        let subs = subs_after(6);
        let mut f = forest_of(&subs);
        let n = f.nodes.len();
        let map = HashMap::from([(ThreadId(7), subs.nodes().to_vec())]);
        f.apply_subagents(&map, &[], &HashMap::new());
        assert_eq!(f.nodes.len(), n);
    }

    #[test]
    fn a_cycle_or_a_missing_parent_falls_back_to_the_thread() {
        let mut subs = subs_after(6).nodes().to_vec();
        subs[0].parent = Some("toolu_task2".into());
        subs[1].parent = Some("toolu_task1".into()); // a loop: the second link is refused
        let titles = HashMap::new();
        let mut f = Forest::default();
        f.apply_subagents(&HashMap::from([(ThreadId(7), subs)]), &[], &titles);
        let root = f.index_of(&NodeKey::Thread(ThreadId(7))).unwrap();
        assert_eq!(f.subtree(root).len(), 3, "thread + both, no loop");
        assert_eq!(f.nodes[root].children.len(), 1);
        // and a parent that is not in the list is the thread
        let mut orphan = subs_after(6).nodes().to_vec();
        orphan[1].parent = Some("nope".into());
        let mut g = Forest::default();
        g.apply_subagents(&HashMap::from([(ThreadId(7), orphan)]), &[], &titles);
        let r = g.index_of(&NodeKey::Thread(ThreadId(7))).unwrap();
        assert_eq!(g.nodes[r].children.len(), 2);
    }

    #[test]
    fn detail_of_a_running_node_shows_activity_timeline_and_children() {
        let f = forest_of(&subs_after(6));
        let a = f.index_of(&key_of(ThreadId(7), "toolu_task1")).unwrap();
        let d = subagent_detail(&f, a, 1_900).unwrap();
        assert_eq!(d.title, "Revisar el parser");
        assert_eq!(d.badges, vec!["Explore".to_string(), "claude-sonnet-4".into()]);
        assert_eq!(d.status_label, "En marcha");
        assert_eq!(d.prompt, "Lee src/parser.rs y dime que falla");
        assert_eq!(d.prompt_lines, 1);
        assert_eq!(d.tool_uses, 3);
        assert_eq!(d.tokens.as_deref(), Some("117"));
        assert_eq!(d.timeline.len(), 3);
        assert_eq!(d.timeline[0].tool, "Leer");
        assert_eq!(d.timeline[0].args, "src/parser.rs");
        assert_eq!(d.timeline[0].result.as_deref(), Some("fn main() {}"));
        assert_eq!(d.timeline[0].state, CallState::Ok);
        assert_eq!(d.timeline[1].state, CallState::Running);
        assert!(d.activity.as_deref().unwrap().starts_with("Delegando"));
        assert_eq!(d.text.as_deref(), Some("Voy a leer el archivo."));
        assert_eq!(d.result, None);
        assert_eq!(d.children.len(), 1);
        assert_eq!(d.children[0].title, "Mirar los tests");
        assert_eq!(d.children[0].activity.as_deref(), Some("Ejecutando cargo test"));
        // elapsed grows with the clock while running
        let later = subagent_detail(&f, a, 61_000).unwrap();
        assert_eq!(later.elapsed, "1 min");
    }

    #[test]
    fn detail_of_a_finished_node_has_result_totals_and_a_frozen_clock() {
        let f = forest_of(&subs_after(FIXTURE.lines().count()));
        let a = f.index_of(&key_of(ThreadId(7), "toolu_task1")).unwrap();
        let d = subagent_detail(&f, a, 9_999_999).unwrap();
        assert_eq!(d.status, NodeStatus::Done);
        assert_eq!(d.status_label, "Terminó");
        assert_eq!(d.result.as_deref(), Some("El parser falla en la linea 12."));
        assert_eq!(d.elapsed, "12 s");
        assert_eq!(d.tokens.as_deref(), Some("5,2 k"));
        assert_eq!(d.activity, None);
        assert!(d.timeline.iter().all(|t| t.state != CallState::Running));
        assert!(!f.has_active(f.index_of(&NodeKey::Thread(ThreadId(7))).unwrap()));
    }

    #[test]
    fn detail_of_something_else_is_none() {
        let f = forest_of(&subs_after(6));
        let root = f.index_of(&NodeKey::Thread(ThreadId(7))).unwrap();
        assert!(subagent_detail(&f, root, 0).is_none());
    }
}
