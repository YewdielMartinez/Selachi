use std::collections::HashMap;
use std::path::PathBuf;

use chat_core::{ThreadId, ThreadRecord, ThreadStatus};
use ui_kit::{AgentMark, RowStatus};

use crate::registry::{RunInfo, RunStatus};

/// Deepest nesting the map walks (the policy allows two hops; this is a safety net against bad data).
pub const MAX_DEPTH: usize = 8;

/// Maximum number of external (non-harness) agent nodes retained per parent session.
pub const MAX_EXTERNAL_PER_SESSION: usize = 200;

/// Identity of a node: a chat thread (a delegated child, or a chat orchestrator), an opaque
/// terminal tab that delegated through the CLI / MCP, or an external coding-agent CLI process.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NodeKey {
    Thread(ThreadId),
    Tab(String),
    External {
        pid: u32,
        started_ms: i64,
    },
    /// A team run (`<team run id>`) or one of its roles that never ran (`<team run id>/<role>`).
    Team(String),
    /// A Claude sub-agent (a `Task` / `Agent` call, `id` = its `tool_use` id) of a chat thread.
    SubAgent {
        thread: ThreadId,
        id: String,
    },
}

impl NodeKey {
    /// The harness run id (the child thread id as text), for thread nodes.
    pub fn run_id(&self) -> Option<String> {
        match self {
            NodeKey::Thread(t) => Some(t.0.to_string()),
            NodeKey::Tab(_)
            | NodeKey::External { .. }
            | NodeKey::Team(_)
            | NodeKey::SubAgent { .. } => None,
        }
    }

    /// Stable text id of the node (what the collapsed set of the preferences stores).
    pub fn id_string(&self) -> String {
        match self {
            NodeKey::Thread(t) => format!("t:{}", t.0),
            NodeKey::Tab(s) => format!("b:{s}"),
            NodeKey::External { pid, started_ms } => format!("e:{pid}:{started_ms}"),
            NodeKey::Team(s) => format!("g:{s}"),
            NodeKey::SubAgent { thread, id } => format!("s:{}:{id}", thread.0),
        }
    }

    /// The OS process id, for external process nodes.
    pub fn external_pid(&self) -> Option<u32> {
        match self {
            NodeKey::External { pid, .. } => Some(*pid),
            NodeKey::Thread(_)
            | NodeKey::Tab(_)
            | NodeKey::Team(_)
            | NodeKey::SubAgent { .. } => None,
        }
    }
}

/// An agent CLI process launched directly outside the Selachi harness (e.g. via bash `agy -p ...`).
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalProc {
    /// Canonical agent id (`"agy"`, `"codex"`, `"claude"`, `"gemini"`, `"opencode"`, ...).
    pub agent: String,
    /// Process id.
    pub pid: u32,
    /// Command line redacted with `store::redact`.
    pub cmdline_redacted: String,
    /// Working directory, if known.
    pub cwd: Option<PathBuf>,
    /// Model parsed from `--model` / `-m`, if present.
    pub model: Option<String>,
    /// Effort parsed from `--effort`, if present.
    pub effort: Option<String>,
    /// Process start timestamp in Unix milliseconds.
    pub started_ms: i64,
    /// Process end timestamp in Unix milliseconds (`None` while running).
    pub ended_ms: Option<i64>,
    /// Exit code if known (`Some(0)` -> Done, `Some(non-zero)` -> Failed).
    pub exit_code: Option<i32>,
    /// CPU usage percentage of this process subtree, if sampled.
    pub cpu_pct: Option<f32>,
    /// Working set (RSS) in bytes of this process subtree.
    pub rss_bytes: u64,
}

/// Extra data about an external (non-harness) agent node that is not on the process itself: the
/// `--title` of `opencode run` (or the session title OpenCode stored), the last tool the session
/// ran (read from `opencode.db`) and the log file its command redirects to (`> ruta.log`).
///
/// Kept apart from [`ExternalProc`] (which mirrors the process snapshot) so the host can enrich a
/// node after it exists without changing the per-process row shape.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalMeta {
    /// Node name (the `--title` / session title).
    pub title: Option<String>,
    /// What the session did last (`bash: cargo test -p auth`).
    pub last_step: Option<String>,
    /// Log file the command redirects to, when it does.
    pub log_path: Option<PathBuf>,
    /// Title of the OpenCode session that delegated this one (`session.parent_id`), if any.
    pub parent_title: Option<String>,
    /// OpenCode session the node runs: its Activity tab shows what that session did.
    pub session_id: Option<String>,
}

impl ExternalMeta {
    /// True when it carries nothing (the map then shows the command line title).
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.last_step.is_none()
            && self.log_path.is_none()
            && self.parent_title.is_none()
            && self.session_id.is_none()
    }
}

impl ExternalProc {
    /// Unique map key for this process instance (PID + start time prevents PID-reuse collisions).
    pub fn key(&self) -> NodeKey {
        NodeKey::External {
            pid: self.pid,
            started_ms: self.started_ms,
        }
    }

    /// Derived lifecycle status of this external process.
    pub fn status(&self) -> NodeStatus {
        match (self.ended_ms, self.exit_code) {
            (None, None) => NodeStatus::Running,
            (_, Some(0)) => NodeStatus::Done,
            (_, Some(_)) => NodeStatus::Failed,
            (Some(_), None) => NodeStatus::Done,
        }
    }

    /// Human Spanish status line, including the exit code when known.
    pub fn status_label(&self) -> String {
        match (self.ended_ms, self.exit_code) {
            (None, None) => "En marcha".to_string(),
            (_, Some(0)) => "Terminó (código 0)".to_string(),
            (_, Some(code)) => format!("Falló (código {code})"),
            (Some(_), None) => "Terminó".to_string(),
        }
    }
}

/// Kind of node in the subagent map.
#[derive(Clone, Debug, PartialEq)]
pub enum NodeKind {
    /// Chat thread (orchestrator or harness delegation).
    Thread,
    /// Terminal tab (orchestrator).
    Tab,
    /// Agent CLI launched outside the Selachi harness.
    External(Box<ExternalProc>),
    /// A team run: the group node of its roles (ola 11).
    Team(Box<crate::teams::TeamInfo>),
    /// A role of a team run that has no run of its own (skipped, pending, refused).
    TeamRole(Box<crate::teams::TeamEntryInfo>),
    /// A Claude sub-agent of a chat thread (snapshot of what the thread state holds).
    SubAgent(Box<chat_core::SubAgentNode>),
}

/// What a node is doing, merged from the registry (what the harness knows) and the thread (what
/// the chat knows: only it can say "waiting for an approval").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeStatus {
    Running,
    /// Blocked on an approval of the user.
    Waiting,
    Done,
    Failed,
    Cancelled,
    TimedOut,
    OverBudget,
    Refused,
    /// The record said `running` but its process was gone or its deadline had long passed: it was
    /// interrupted (Selachi or selachi-agent closed mid-run), not the agent failing.
    Interrupted,
    /// Nothing is known (an orchestrator that is idle, a thread that never ran).
    Idle,
}

impl NodeStatus {
    /// The glyph of the row, `None` when the status word alone says it.
    pub fn glyph(self) -> Option<RowStatus> {
        match self {
            NodeStatus::Running => Some(RowStatus::Working),
            NodeStatus::Waiting => Some(RowStatus::Waiting),
            NodeStatus::Done => Some(RowStatus::Done),
            NodeStatus::Failed
            | NodeStatus::TimedOut
            | NodeStatus::OverBudget
            | NodeStatus::Refused => Some(RowStatus::Error),
            // Interrupted gets its own mark in `parts::status_mark`, not the generic failure glyph.
            NodeStatus::Cancelled | NodeStatus::Interrupted | NodeStatus::Idle => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            NodeStatus::Running => "En marcha",
            NodeStatus::Waiting => "Espera aprobación",
            NodeStatus::Done => "Terminó",
            NodeStatus::Failed => "Falló",
            NodeStatus::Cancelled => "Cancelado",
            NodeStatus::TimedOut => "Tiempo agotado",
            NodeStatus::OverBudget => "Sin presupuesto",
            NodeStatus::Refused => "Rechazado",
            NodeStatus::Interrupted => "Interrumpida",
            NodeStatus::Idle => "Inactivo",
        }
    }

    /// Still in flight (Running or Waiting): it can be cancelled and its duration keeps growing.
    pub fn is_active(self) -> bool {
        matches!(self, NodeStatus::Running | NodeStatus::Waiting)
    }

    pub fn is_failure(self) -> bool {
        matches!(
            self,
            NodeStatus::Failed
                | NodeStatus::TimedOut
                | NodeStatus::OverBudget
                | NodeStatus::Refused
        )
    }

    /// Finished for good (done, failed, cancelled, timed out, over budget, refused, interrupted):
    /// eligible for the «Limpiar terminados» cleanup. Idle (an orchestrator with no run) is not.
    pub fn is_terminated(self) -> bool {
        matches!(
            self,
            NodeStatus::Done
                | NodeStatus::Failed
                | NodeStatus::Cancelled
                | NodeStatus::TimedOut
                | NodeStatus::OverBudget
                | NodeStatus::Refused
                | NodeStatus::Interrupted
        )
    }
}

/// Merges the registry status with the live thread status.
pub fn derive_status(run: Option<&RunInfo>, thread: Option<&ThreadRecord>) -> NodeStatus {
    let t = thread.map(|t| t.status);
    if let Some(rs) = run.and_then(|r| r.status) {
        return match rs {
            RunStatus::Running if t == Some(ThreadStatus::WaitingForInput) => NodeStatus::Waiting,
            RunStatus::Running => NodeStatus::Running,
            RunStatus::Done => NodeStatus::Done,
            RunStatus::Error => NodeStatus::Failed,
            RunStatus::Cancelled => NodeStatus::Cancelled,
            RunStatus::TimedOut => NodeStatus::TimedOut,
            RunStatus::BudgetExceeded => NodeStatus::OverBudget,
            RunStatus::Interrupted => NodeStatus::Interrupted,
            RunStatus::Refused => NodeStatus::Refused,
        };
    }
    match t {
        Some(ThreadStatus::Working) => NodeStatus::Running,
        Some(ThreadStatus::WaitingForInput) => NodeStatus::Waiting,
        Some(ThreadStatus::Done) => NodeStatus::Done,
        Some(ThreadStatus::Error) => NodeStatus::Failed,
        Some(ThreadStatus::Idle) | None => NodeStatus::Idle,
    }
}

/// Normalized id of an agent name (`"Claude Code"` -> `claude`, `"gemini (ACP)"` -> `gemini`,
/// `"Antigravity"` -> `agy`): what the harness takes as `agent`.
pub fn agent_id(name: &str) -> String {
    let n = name.trim().to_ascii_lowercase();
    let n = n.trim_end_matches("(acp)").trim();
    match n {
        "claude code" | "claude-code" | "claude" => "claude".into(),
        "antigravity" | "agy" => "agy".into(),
        other => other.replace(' ', "-"),
    }
}

/// Human name of an agent id.
pub fn agent_display(name: &str) -> String {
    match agent_id(name).as_str() {
        "claude" => "Claude Code".into(),
        "codex" => "Codex".into(),
        "opencode" => "OpenCode".into(),
        "gemini" => "Gemini".into(),
        "agy" => "Antigravity".into(),
        _ => name.trim().to_string(),
    }
}

/// One node of the map.
#[derive(Clone, Debug)]
pub struct MapNode {
    pub key: NodeKey,
    pub kind: NodeKind,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// 0 for an orchestrator.
    pub depth: usize,
    pub title: String,
    /// Normalized agent id (`claude`, `codex`...), empty when unknown.
    pub agent: String,
    pub mark: AgentMark,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub status: NodeStatus,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
    pub tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub files: usize,
    pub worktree: Option<PathBuf>,
    /// The project folder it works on (what «Agrupar por proyecto» uses).
    pub project: Option<PathBuf>,
    pub launcher: Option<String>,
    pub profile: Option<String>,
    pub permission: Option<String>,
    pub run: Option<RunInfo>,
    pub thread: Option<ThreadRecord>,
    /// The team run and role this node belongs to (ola 11); `None` for everything else.
    pub team: Option<crate::teams::TeamTag>,
}

impl MapNode {
    pub fn is_root(&self) -> bool {
        self.parent.is_none()
    }

    pub fn is_external(&self) -> bool {
        matches!(self.kind, NodeKind::External(_))
    }

    pub fn external(&self) -> Option<&ExternalProc> {
        match &self.kind {
            NodeKind::External(ext) => Some(ext),
            NodeKind::Thread
            | NodeKind::Tab
            | NodeKind::Team(_)
            | NodeKind::TeamRole(_)
            | NodeKind::SubAgent(_) => None,
        }
    }

    /// The Claude sub-agent this node stands for.
    pub fn subagent(&self) -> Option<&chat_core::SubAgentNode> {
        match &self.kind {
            NodeKind::SubAgent(s) => Some(s),
            _ => None,
        }
    }

    /// The team run this node is the group of.
    pub fn team_group(&self) -> Option<&crate::teams::TeamInfo> {
        match &self.kind {
            NodeKind::Team(t) => Some(t),
            _ => None,
        }
    }

    /// A role of a team run that never ran.
    pub fn team_role(&self) -> Option<&crate::teams::TeamEntryInfo> {
        match &self.kind {
            NodeKind::TeamRole(e) => Some(e),
            _ => None,
        }
    }

    /// Milliseconds it ran (so far, while it is active). `None` without a start time.
    pub fn duration_ms(&self, now_ms: i64) -> Option<i64> {
        let start = self.started_ms?;
        let end = match (self.finished_ms, self.status.is_active()) {
            (Some(f), _) => f,
            (None, true) => now_ms,
            (None, false) => return None,
        };
        Some((end - start).max(0))
    }

    /// The run id (child thread id as text), when the node is a thread.
    pub fn run_id(&self) -> Option<String> {
        self.key.run_id()
    }

    /// Finished with changes that were never applied: the cleanup keeps it so the user can review
    /// or apply them.
    pub fn has_pending_changes(&self) -> bool {
        self.run.as_ref().is_some_and(|r| {
            r.applied_ms.is_none()
                && r.result
                    .as_ref()
                    .is_some_and(|res| !res.files_changed.is_empty())
        })
    }
}

/// What [`build_forest`] reads.
pub struct ForestInput<'a> {
    pub threads: &'a [ThreadRecord],
    pub runs: &'a [RunInfo],
    /// An orchestrator to show even when it has not delegated anything yet.
    pub wanted: Option<&'a NodeKey>,
    pub now_ms: i64,
    /// Names the host gives to terminal tabs (`tab id -> title`).
    pub tab_titles: &'a HashMap<String, String>,
    /// External (non-harness) agent processes grouped by their parent thread/tab.
    pub external: &'a HashMap<NodeKey, Vec<ExternalProc>>,
}

/// Counters of a subtree (the header of the map).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    /// Harness delegations (the root and external processes excluded).
    pub runs: usize,
    /// External (non-harness) agent processes under the root.
    pub external: usize,
    pub running: usize,
    pub waiting: usize,
    pub failed: usize,
    pub tokens: u64,
    pub cost_usd: f64,
    pub files: usize,
}
