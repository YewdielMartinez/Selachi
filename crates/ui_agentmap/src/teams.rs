//! Teams of specialised agents in the map (ola 11): a team run is a **group node** whose children are
//! one node per role; the inspector of the group shows each role's report and the synthesis.
//!
//! The harness writes `agent-runs\team-<id>.json` (see `agent_harness::teams::record`) next to the run
//! files. Like [`crate::registry`] it is read leniently (every field on its own), and added to the
//! forest **after** [`crate::build_forest`]: the role runs are ordinary run nodes that this module
//! moves under the group; roles that never ran (skipped by `when`, pending, refused) get a placeholder
//! node, so the map always shows one node per role.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chat_core::ThreadId;
use serde_json::Value;
use ui_kit::AgentMark;

use crate::tree::{Forest, MapNode, NodeKey, NodeKind, NodeStatus, make_node};

/// State of a role (`RoleState` of the harness).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleState {
    Pending,
    Running,
    Done,
    Error,
    Cancelled,
    TimedOut,
    BudgetExceeded,
    Refused,
    Skipped,
}

impl RoleState {
    pub fn parse(s: &str) -> RoleState {
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "running" => RoleState::Running,
            "done" => RoleState::Done,
            "error" => RoleState::Error,
            "cancelled" | "canceled" => RoleState::Cancelled,
            "timed_out" => RoleState::TimedOut,
            "budget_exceeded" => RoleState::BudgetExceeded,
            "refused" => RoleState::Refused,
            "skipped" => RoleState::Skipped,
            _ => RoleState::Pending,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RoleState::Pending => "En espera",
            RoleState::Running => "En marcha",
            RoleState::Done => "Terminó",
            RoleState::Error => "Falló",
            RoleState::Cancelled => "Cancelado",
            RoleState::TimedOut => "Tiempo agotado",
            RoleState::BudgetExceeded => "Sin presupuesto",
            RoleState::Refused => "Rechazado",
            RoleState::Skipped => "Omitido",
        }
    }

    pub fn node_status(self) -> NodeStatus {
        match self {
            RoleState::Pending | RoleState::Skipped => NodeStatus::Idle,
            RoleState::Running => NodeStatus::Running,
            RoleState::Done => NodeStatus::Done,
            RoleState::Error => NodeStatus::Failed,
            RoleState::Cancelled => NodeStatus::Cancelled,
            RoleState::TimedOut => NodeStatus::TimedOut,
            RoleState::BudgetExceeded => NodeStatus::OverBudget,
            RoleState::Refused => NodeStatus::Refused,
        }
    }
}

/// State of the whole team run (`TeamStatus` of the harness).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeamState {
    Running,
    Done,
    Partial,
    Error,
    Cancelled,
}

impl TeamState {
    pub fn parse(s: &str) -> TeamState {
        match s.trim().to_ascii_lowercase().as_str() {
            "done" => TeamState::Done,
            "partial" => TeamState::Partial,
            "error" => TeamState::Error,
            "cancelled" | "canceled" => TeamState::Cancelled,
            _ => TeamState::Running,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TeamState::Running => "En marcha",
            TeamState::Done => "Terminó",
            TeamState::Partial => "Parcial: algún rol falló",
            TeamState::Error => "Falló",
            TeamState::Cancelled => "Cancelado",
        }
    }

    pub fn node_status(self) -> NodeStatus {
        match self {
            TeamState::Running => NodeStatus::Running,
            TeamState::Done => NodeStatus::Done,
            TeamState::Partial | TeamState::Error => NodeStatus::Failed,
            TeamState::Cancelled => NodeStatus::Cancelled,
        }
    }
}

/// One role of a team run.
#[derive(Clone, Debug, PartialEq)]
pub struct TeamEntryInfo {
    pub role: String,
    pub label: String,
    /// `role`, `executor`, `review` or `synthesis`.
    pub phase: String,
    pub state: RoleState,
    pub run_id: Option<String>,
    pub reason: Option<String>,
    pub summary: Option<String>,
    pub files_changed: Vec<String>,
    pub billable_tokens: u64,
    pub cost_usd: f64,
    pub budget_tokens: Option<u64>,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
    pub worktree_path: Option<PathBuf>,
    pub agent: Option<String>,
}

impl TeamEntryInfo {
    /// «Ejecutor», «Revisor», «Síntesis» or empty.
    pub fn phase_label(&self) -> &'static str {
        match self.phase.as_str() {
            "executor" => "Ejecutor",
            "review" => "Revisor",
            "synthesis" => "Síntesis",
            _ => "",
        }
    }
}

/// The merge of the reports.
#[derive(Clone, Debug, PartialEq)]
pub struct SynthesisInfo {
    /// `orchestrator` or the name of the role that merged.
    pub by: String,
    pub report: Option<String>,
    /// For `orchestrator`: what to ask to merge them.
    pub prompt: Option<String>,
}

/// A team run as the harness recorded it.
#[derive(Clone, Debug, PartialEq)]
pub struct TeamInfo {
    pub team_run_id: String,
    pub team: String,
    /// `broadcast`, `review` or `synthesis`.
    pub mode: String,
    pub task: String,
    pub project_root: Option<PathBuf>,
    pub parent_thread_id: Option<i64>,
    pub parent_tab: Option<String>,
    pub launcher: Option<String>,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
    pub status: TeamState,
    pub budget_tokens: Option<u64>,
    pub tokens_used: u64,
    pub max_concurrent: usize,
    pub entries: Vec<TeamEntryInfo>,
    pub synthesis: Option<SynthesisInfo>,
    pub notes: Vec<String>,
}

impl TeamInfo {
    /// «Difusión», «Revisión» or «Síntesis».
    pub fn mode_label(&self) -> &'static str {
        match self.mode.as_str() {
            "review" => "Revisión",
            "synthesis" => "Síntesis",
            _ => "Difusión",
        }
    }

    pub fn cost_usd(&self) -> f64 {
        self.entries.iter().map(|e| e.cost_usd).sum()
    }

    pub fn is_active(&self) -> bool {
        self.status == TeamState::Running
    }
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
}

fn i(v: &Value, k: &str) -> Option<i64> {
    v.get(k)
        .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
}

fn u(v: &Value, k: &str) -> Option<u64> {
    i(v, k).and_then(|n| u64::try_from(n).ok())
}

fn parse_entry(v: &Value) -> Option<TeamEntryInfo> {
    if !v.is_object() {
        return None;
    }
    let role = s(v, "role")?;
    Some(TeamEntryInfo {
        label: s(v, "label").unwrap_or_else(|| role.clone()),
        role,
        phase: s(v, "phase").unwrap_or_else(|| "role".into()),
        state: RoleState::parse(&s(v, "state").unwrap_or_default()),
        run_id: s(v, "run_id"),
        reason: s(v, "reason"),
        summary: s(v, "summary"),
        files_changed: v
            .get("files_changed")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        billable_tokens: u(v, "billable_tokens").unwrap_or(0),
        cost_usd: v.get("cost_usd").and_then(Value::as_f64).unwrap_or(0.0),
        budget_tokens: u(v, "budget_tokens"),
        started_ms: i(v, "started_ms"),
        finished_ms: i(v, "finished_ms"),
        worktree_path: s(v, "worktree_path").map(PathBuf::from),
        agent: s(v, "agent"),
    })
}

impl TeamInfo {
    /// Parses one `team-<id>.json`. `None` when it is not a team record.
    pub fn from_value(v: &Value) -> Option<TeamInfo> {
        let team_run_id = s(v, "team_run_id")?;
        let entries: Vec<TeamEntryInfo> = v
            .get("entries")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(parse_entry).collect())
            .unwrap_or_default();
        Some(TeamInfo {
            team: s(v, "team").unwrap_or_else(|| "Equipo".into()),
            mode: s(v, "mode").unwrap_or_else(|| "broadcast".into()),
            task: s(v, "task").unwrap_or_default(),
            project_root: s(v, "project_root").map(PathBuf::from),
            parent_thread_id: i(v, "parent_thread_id"),
            parent_tab: s(v, "parent_tab"),
            launcher: s(v, "launcher"),
            started_ms: i(v, "started_ms"),
            finished_ms: i(v, "finished_ms"),
            status: TeamState::parse(&s(v, "status").unwrap_or_default()),
            budget_tokens: u(v, "budget_tokens"),
            tokens_used: u(v, "tokens_used").unwrap_or(0),
            max_concurrent: u(v, "max_concurrent").unwrap_or(1) as usize,
            synthesis: v
                .get("synthesis")
                .filter(|x| x.is_object())
                .map(|x| SynthesisInfo {
                    by: s(x, "by").unwrap_or_default(),
                    report: s(x, "report"),
                    prompt: s(x, "prompt"),
                }),
            notes: v
                .get("notes")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            entries,
            team_run_id,
        })
    }

    pub fn from_json(text: &str) -> Option<TeamInfo> {
        TeamInfo::from_value(&serde_json::from_str(text).ok()?)
    }
}

/// Every `team-*.json` of the registry folder, oldest first. A missing folder is an empty list.
pub fn read_teams(dir: &Path) -> Vec<TeamInfo> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<TeamInfo> = rd
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.starts_with("team-") && n.ends_with(".json")
        })
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| TeamInfo::from_json(&t))
        .collect();
    out.sort_by_key(|t| t.started_ms.unwrap_or(0));
    out
}

/// What a node of a team run remembers about it: the run it belongs to and its role.
#[derive(Clone, Debug, PartialEq)]
pub struct TeamTag {
    pub team_run_id: String,
    pub team: String,
    pub role: String,
    pub phase: String,
}

fn group_key(id: &str) -> NodeKey {
    NodeKey::Team(id.to_string())
}

fn placeholder_key(id: &str, role: &str) -> NodeKey {
    NodeKey::Team(format!("{id}/{role}"))
}

pub(crate) fn blank(key: NodeKey, kind: NodeKind, title: String, status: NodeStatus) -> MapNode {
    MapNode {
        key,
        kind,
        parent: None,
        children: Vec::new(),
        depth: 0,
        title,
        agent: String::new(),
        mark: AgentMark::Unknown,
        model: None,
        effort: None,
        status,
        started_ms: None,
        finished_ms: None,
        tokens: None,
        cost_usd: None,
        files: 0,
        worktree: None,
        project: None,
        launcher: None,
        profile: None,
        permission: None,
        run: None,
        thread: None,
        team: None,
    }
}

impl Forest {
    /// Groups the role runs of every team under a group node (see the module docs). The run nodes
    /// keep their identity (selecting one opens the ordinary inspector); only their parent and title
    /// change.
    pub fn apply_teams(&mut self, teams: &[TeamInfo], tab_titles: &HashMap<String, String>) {
        for team in teams.iter().filter(|t| !t.entries.is_empty()) {
            let gkey = group_key(&team.team_run_id);
            if self.index.contains_key(&gkey) {
                continue;
            }
            let g = self.nodes.len();
            let mut node = blank(
                gkey.clone(),
                NodeKind::Team(Box::new(team.clone())),
                team_title(team),
                team.status.node_status(),
            );
            node.started_ms = team.started_ms;
            node.finished_ms = team.finished_ms;
            node.tokens = Some(team.tokens_used);
            node.cost_usd = Some(team.cost_usd());
            node.files = team.entries.iter().map(|e| e.files_changed.len()).sum();
            node.project = team.project_root.clone();
            node.launcher = team.launcher.clone();
            self.index.insert(gkey, g);
            self.nodes.push(node);

            // the orchestrator the team was launched from (made when no run of it exists yet)
            let parent_key = match (team.parent_thread_id, team.parent_tab.as_deref()) {
                (Some(t), _) => NodeKey::Thread(ThreadId(t)),
                (None, tab) => NodeKey::Tab(tab.unwrap_or_default().to_string()),
            };
            let parent = match self.index.get(&parent_key).copied() {
                Some(p) => p,
                None => {
                    let p = self.nodes.len();
                    self.index.insert(parent_key.clone(), p);
                    self.nodes
                        .push(make_node(parent_key.clone(), None, None, tab_titles));
                    self.roots.push(p);
                    p
                }
            };
            self.nodes[g].parent = Some(parent);
            self.nodes[parent].children.push(g);

            for e in &team.entries {
                let run_key = e
                    .run_id
                    .as_deref()
                    .and_then(|r| r.parse::<i64>().ok())
                    .map(|r| NodeKey::Thread(ThreadId(r)));
                let tag = TeamTag {
                    team_run_id: team.team_run_id.clone(),
                    team: team.team.clone(),
                    role: e.role.clone(),
                    phase: e.phase.clone(),
                };
                let idx = match run_key.and_then(|k| self.index.get(&k).copied()) {
                    Some(n) => {
                        // detach from the orchestrator, hang from the group
                        if let Some(old) = self.nodes[n].parent {
                            self.nodes[old].children.retain(|c| *c != n);
                        }
                        self.nodes[n].title = role_title(e);
                        n
                    }
                    None => {
                        let n = self.nodes.len();
                        let mut p = blank(
                            placeholder_key(&team.team_run_id, &e.role),
                            NodeKind::TeamRole(Box::new(e.clone())),
                            role_title(e),
                            e.state.node_status(),
                        );
                        p.started_ms = e.started_ms;
                        p.finished_ms = e.finished_ms;
                        p.project = team.project_root.clone();
                        self.index.insert(p.key.clone(), n);
                        self.nodes.push(p);
                        n
                    }
                };
                self.nodes[idx].parent = Some(g);
                self.nodes[idx].team = Some(tag);
                self.nodes[g].children.push(idx);
            }
        }
        if teams.iter().any(|t| !t.entries.is_empty()) {
            self.relayout();
        }
    }

    /// Depths and the order of the roots after nodes moved.
    pub(crate) fn relayout(&mut self) {
        // an orchestrator left with nothing under it is not worth a row (it only existed for the runs)
        let empty: Vec<usize> = self
            .roots
            .iter()
            .copied()
            .filter(|r| {
                self.nodes[*r].children.is_empty()
                    && self.nodes[*r].run.is_none()
                    && self.nodes[*r].thread.is_none()
            })
            .collect();
        if !empty.is_empty() {
            self.roots.retain(|r| !empty.contains(r));
        }
        let mut stack: Vec<(usize, usize)> = self.roots.iter().map(|r| (*r, 0)).collect();
        while let Some((n, d)) = stack.pop() {
            self.nodes[n].depth = d;
            if d < crate::tree::MAX_DEPTH {
                for c in self.nodes[n].children.clone() {
                    stack.push((c, d + 1));
                }
            }
        }
        let mut roots = std::mem::take(&mut self.roots);
        roots.sort_by_key(|r| std::cmp::Reverse(self.last_activity(*r)));
        self.roots = roots;
    }
}

fn team_title(t: &TeamInfo) -> String {
    let task = crate::title::meaningful_sentence(&t.task).unwrap_or_default();
    if task.is_empty() {
        format!("Equipo {}", t.team)
    } else {
        format!("{} · {}", t.team, task)
    }
}

fn role_title(e: &TeamEntryInfo) -> String {
    match e.phase_label() {
        "" => e.label.clone(),
        p => format!("{} · {p}", e.label),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{ForestInput, build_forest};
    use serde_json::json;

    fn record() -> Value {
        json!({
            "team_run_id": "5000", "team": "Revisión", "mode": "review",
            "task": "Arregla el login", "project_root": "C:/p",
            "parent_tab": "7", "launcher": "mcp",
            "started_ms": 1000, "finished_ms": null, "status": "running",
            "budget_tokens": 900, "tokens_used": 30, "max_concurrent": 3,
            "entries": [
                {"role": "backend", "label": "Backend", "phase": "executor", "state": "done", "run_id": "11",
                 "summary": "cambié a.rs", "files_changed": ["a.rs"], "billable_tokens": 20, "cost_usd": 0.5},
                {"role": "tester", "label": "Tester", "phase": "review", "state": "running", "run_id": "12"},
                {"role": "sec", "label": "Seguridad", "phase": "review", "state": "skipped", "reason": "no match"},
            ],
            "synthesis": {"by": "orchestrator", "prompt": "junta"},
            "notes": ["n"]
        })
    }

    #[test]
    fn a_record_parses_and_junk_is_ignored() {
        let t = TeamInfo::from_value(&record()).unwrap();
        assert_eq!(
            (t.team.as_str(), t.mode_label(), t.status),
            ("Revisión", "Revisión", TeamState::Running)
        );
        assert_eq!(t.entries.len(), 3);
        assert_eq!(t.entries[0].phase_label(), "Ejecutor");
        assert_eq!(t.entries[2].state, RoleState::Skipped);
        assert_eq!(t.synthesis.as_ref().unwrap().by, "orchestrator");
        assert!((t.cost_usd() - 0.5).abs() < 1e-9);
        assert!(
            TeamInfo::from_json("{\"run_id\":\"1\"}").is_none(),
            "a run is not a team"
        );
        assert!(TeamInfo::from_json("nope").is_none());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("team-5000.json"), record().to_string()).unwrap();
        std::fs::write(dir.path().join("team-1.json"), "{broken").unwrap();
        std::fs::write(dir.path().join("12.json"), r#"{"run_id":"12"}"#).unwrap();
        assert_eq!(read_teams(dir.path()).len(), 1);
        assert!(read_teams(&dir.path().join("nope")).is_empty());
    }

    fn run_info(id: i64, tab: &str) -> crate::registry::RunInfo {
        crate::registry::RunInfo {
            run_id: id.to_string(),
            thread_id: Some(id),
            agent: Some("codex".into()),
            parent_tab: Some(tab.into()),
            started_ms: Some(2000 + id),
            status: Some(crate::registry::RunStatus::Done),
            prompt: Some("Eres «Backend» en el equipo".into()),
            ..crate::registry::RunInfo::default()
        }
    }

    #[test]
    fn a_team_is_one_group_with_a_node_per_role() {
        let runs = vec![run_info(11, "7"), run_info(12, "7"), run_info(99, "7")];
        let titles = HashMap::new();
        let external = HashMap::new();
        let mut f = build_forest(&ForestInput {
            threads: &[],
            runs: &runs,
            wanted: None,
            now_ms: 10_000,
            tab_titles: &titles,
            external: &external,
        });
        let before_roots = f.roots.len();
        let team = TeamInfo::from_value(&record()).unwrap();
        f.apply_teams(std::slice::from_ref(&team), &titles);
        assert_eq!(f.roots.len(), before_roots);
        let g = f.index_of(&NodeKey::Team("5000".into())).unwrap();
        let group = &f.nodes[g];
        assert!(matches!(group.kind, NodeKind::Team(_)));
        assert_eq!(group.children.len(), 3, "one node per role");
        assert_eq!(group.status, NodeStatus::Running);
        assert_eq!(group.depth, 1, "under the terminal tab that launched it");
        // the role runs moved under the group and keep their identity
        let backend = f.index_of(&NodeKey::Thread(ThreadId(11))).unwrap();
        assert_eq!(f.nodes[backend].parent, Some(g));
        assert_eq!(f.nodes[backend].title, "Backend · Ejecutor");
        assert_eq!(f.nodes[backend].depth, 2);
        assert_eq!(f.nodes[backend].team.as_ref().unwrap().role, "backend");
        // the run that is not part of the team stays under the tab
        let other = f.index_of(&NodeKey::Thread(ThreadId(99))).unwrap();
        assert_eq!(f.nodes[other].parent, f.nodes[g].parent);
        // a role that never ran is a placeholder
        let sec = f.index_of(&NodeKey::Team("5000/sec".into())).unwrap();
        assert!(matches!(f.nodes[sec].kind, NodeKind::TeamRole(_)));
        assert_eq!(f.nodes[sec].parent, Some(g));
        assert_eq!(f.nodes[sec].status, NodeStatus::Idle);
        // the group's subtree totals cover its roles
        let tab = f.nodes[g].parent.unwrap();
        let totals = f.totals(tab);
        assert_eq!(totals.runs, 3, "the group and the placeholder are not runs");
        // applying twice does not duplicate
        let n = f.nodes.len();
        f.apply_teams(&[team], &titles);
        assert_eq!(f.nodes.len(), n);
    }

    #[test]
    fn a_team_whose_orchestrator_has_no_runs_still_shows_up() {
        let titles = HashMap::new();
        let external = HashMap::new();
        let mut f = build_forest(&ForestInput {
            threads: &[],
            runs: &[],
            wanted: None,
            now_ms: 10_000,
            tab_titles: &titles,
            external: &external,
        });
        assert!(f.is_empty());
        let mut v = record();
        v["entries"] = json!([{"role": "a", "label": "A", "state": "pending"}]);
        f.apply_teams(&[TeamInfo::from_value(&v).unwrap()], &titles);
        assert_eq!(f.roots.len(), 1);
        let g = f.index_of(&NodeKey::Team("5000".into())).unwrap();
        assert_eq!(f.nodes[g].children.len(), 1);
        assert_eq!(f.nodes[f.roots[0]].children, vec![g]);
    }
}
