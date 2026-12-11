use std::path::PathBuf;

use agents_driver::{
    AgentCaps, ContextReport, McpServerInfo, ModeInfo, SlashCommand, TaskState, ToolKind,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{CostSource, Role, ThreadStatus};

/// Tool inputs are capped at this many bytes (serialized) before they enter the model.
pub const MAX_TOOL_INPUT_BYTES: usize = 4 * 1024;

// ---------------------------------------------------------------------------
// Blocks
// ---------------------------------------------------------------------------

/// Display class of a tool call, finer than [`ToolKind`] (it knows "list").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolClass {
    List,
    Search,
    /// A file read.
    File,
    Edit,
    Command,
    Web,
    Task,
    Other,
}

impl ToolClass {
    /// Part of an "Explored" group.
    pub fn is_explore(self) -> bool {
        matches!(self, Self::List | Self::Search | Self::File)
    }
}

const LIST_NAMES: &[&str] = &[
    "ls",
    "list",
    "list_dir",
    "listdir",
    "list_directory",
    "list-directory",
    "list_files",
    "directory_list",
    "readdir",
];

fn is_list_name(s: &str) -> bool {
    let l = s.trim().to_ascii_lowercase();
    LIST_NAMES.contains(&l.as_str())
        // MCP style `server/list_dir`
        || l.rsplit('/').next().is_some_and(|t| LIST_NAMES.contains(&t))
}

/// Classify a tool call. `title` is only consulted for generic ACP `other` calls (OpenCode names
/// its list tool in the title).
pub fn classify(kind: &ToolKind, title: &str) -> ToolClass {
    match kind {
        ToolKind::Read => ToolClass::File,
        ToolKind::Search => ToolClass::Search,
        ToolKind::Edit | ToolKind::Write => ToolClass::Edit,
        ToolKind::Command => ToolClass::Command,
        ToolKind::Web => ToolClass::Web,
        ToolKind::Task => ToolClass::Task,
        ToolKind::Other(name) => {
            if is_list_name(name) {
                return ToolClass::List;
            }
            if name.eq_ignore_ascii_case("other") {
                let first = title.split_whitespace().next().unwrap_or("");
                if is_list_name(first) {
                    return ToolClass::List;
                }
            }
            ToolClass::Other
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolStatus {
    Running,
    Ok,
    Failed,
    /// The turn ended before a result arrived (interrupted, crashed).
    Cancelled,
}

/// One tool call (a row in the conversation).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolRun {
    /// The agent's tool call id (unique within the thread session).
    pub id: String,
    pub kind: ToolKind,
    pub class: ToolClass,
    pub title: String,
    /// Truncated to [`MAX_TOOL_INPUT_BYTES`].
    pub input: Value,
    pub status: ToolStatus,
    /// Result summary (already shortened by the driver).
    pub summary: Option<String>,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
}

impl ToolRun {
    /// Wall-clock duration once finished.
    pub fn duration_ms(&self) -> Option<i64> {
        self.finished_ms.map(|f| (f - self.started_ms).max(0))
    }

    pub fn is_running(&self) -> bool {
        self.status == ToolStatus::Running
    }
}

/// Counts per class of an [`ExploreGroup`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExploreCounts {
    pub lists: usize,
    pub searches: usize,
    pub files: usize,
}

/// Consecutive Read/Search/List calls, collapsed into one line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ExploreGroup {
    pub runs: Vec<ToolRun>,
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl ExploreGroup {
    pub fn counts(&self) -> ExploreCounts {
        let mut c = ExploreCounts::default();
        for r in &self.runs {
            match r.class {
                ToolClass::List => c.lists += 1,
                ToolClass::Search => c.searches += 1,
                ToolClass::File => c.files += 1,
                _ => {}
            }
        }
        c
    }

    /// `"Explored · 1 list · 2 searches · 1 file"` (zero counts are omitted; order: lists,
    /// searches, files).
    pub fn label(&self) -> String {
        let c = self.counts();
        let mut parts = Vec::new();
        if c.lists > 0 {
            parts.push(plural(c.lists, "list", "lists"));
        }
        if c.searches > 0 {
            parts.push(plural(c.searches, "search", "searches"));
        }
        if c.files > 0 {
            parts.push(plural(c.files, "file", "files"));
        }
        if parts.is_empty() {
            "Explored".to_string()
        } else {
            format!("Explored · {}", parts.join(" · "))
        }
    }

    /// Any call still waiting for its result.
    pub fn is_running(&self) -> bool {
        self.runs.iter().any(ToolRun::is_running)
    }
}

fn default_true() -> bool {
    true
}

/// Reasoning text. `collapsed` is the default view state (always `true` from the model; the UI
/// keeps its own expand toggles).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThinkingBlock {
    pub text: String,
    #[serde(default = "default_true")]
    pub collapsed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ApprovalState {
    Pending,
    Allowed,
    Denied,
    AlwaysAllowed,
    /// The turn ended (or the agent died) before the user answered.
    Expired,
}

/// An approval request shown inline in the conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRow {
    pub request_id: String,
    pub tool: String,
    pub detail: String,
    pub state: ApprovalState,
    pub received_ms: i64,
    pub decided_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    /// Markdown text (streamed deltas are appended to the last open text block).
    Text {
        text: String,
    },
    Thinking(ThinkingBlock),
    Explored(ExploreGroup),
    /// A command row (status, duration).
    Command(ToolRun),
    /// Edit / Write / Web / Task / other tool row.
    Tool(ToolRun),
    Approval(ApprovalRow),
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

/// Token usage summed over the usage events of a message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageUsage {
    pub input: u64,
    pub output: u64,
    pub cache_create: u64,
    pub cache_read: u64,
}

impl MessageUsage {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_create + self.cache_read
    }
}

/// Cost of one message.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MessageCost {
    pub usd: f64,
    /// `Reported` only when every part came from the agent; a mix degrades to `Estimated`.
    pub source: CostSource,
}

/// A git checkpoint taken right before a user turn (A10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRef {
    pub id: String,
    pub label: String,
}

/// A user message sent while the agent was still working. It waits in order and is delivered as
/// a normal turn once the current one finishes successfully (see [`crate::ThreadRuntime`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedMessage {
    /// Per-thread id (monotonic while the message waits).
    pub id: i64,
    pub text: String,
    pub attachments: Vec<PathBuf>,
    pub created_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// Index in the thread (`ThreadState::messages[seq]`), also the persisted `seq`.
    pub seq: u32,
    pub role: Role,
    pub created_ms: i64,
    pub blocks: Vec<Block>,
    pub usage: Option<MessageUsage>,
    pub cost: Option<MessageCost>,
    /// User messages: files attached to the turn.
    pub attachments: Vec<PathBuf>,
    /// User messages: checkpoint taken just before this turn.
    pub checkpoint: Option<CheckpointRef>,
    /// Assistant messages: still being produced (not persisted yet).
    pub streaming: bool,
}

impl Message {
    /// Concatenated text blocks.
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for b in &self.blocks {
            if let Block::Text { text } = b {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(text);
            }
        }
        out
    }

    /// All tool runs of the message, in order.
    pub fn tool_runs(&self) -> impl Iterator<Item = &ToolRun> {
        self.blocks
            .iter()
            .flat_map(|b| -> Box<dyn Iterator<Item = &ToolRun> + '_> {
                match b {
                    Block::Explored(g) => Box::new(g.runs.iter()),
                    Block::Command(r) | Block::Tool(r) => Box::new(std::iter::once(r)),
                    _ => Box::new(std::iter::empty()),
                }
            })
    }
}

/// What is stored in `messages.content_json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MessageContent {
    pub blocks: Vec<Block>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<CheckpointRef>,
}

// ---------------------------------------------------------------------------
// Plan, usage, context
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanItem {
    pub text: String,
    pub state: TaskState,
}

/// The agent's checklist ("0/4").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Plan {
    pub items: Vec<PlanItem>,
}

impl Plan {
    /// `(done, total)`.
    pub fn progress(&self) -> (usize, usize) {
        let done = self
            .items
            .iter()
            .filter(|i| i.state == TaskState::Done)
            .count();
        (done, self.items.len())
    }

    /// `"2/4"`.
    pub fn label(&self) -> String {
        let (d, t) = self.progress();
        format!("{d}/{t}")
    }

    /// Items that are not done yet.
    pub fn open_items(&self) -> impl Iterator<Item = &PlanItem> {
        self.items.iter().filter(|i| i.state != TaskState::Done)
    }
}

/// Thread-level totals.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UsageTotals {
    pub input: u64,
    pub output: u64,
    pub cache_create: u64,
    pub cache_read: u64,
    /// Sum of agent-reported costs (exact).
    pub cost_reported_usd: f64,
    /// Sum of price-table estimates.
    pub cost_estimated_usd: f64,
}

impl UsageTotals {
    pub fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_create + self.cache_read
    }

    pub fn cost_usd(&self) -> f64 {
        self.cost_reported_usd + self.cost_estimated_usd
    }

    /// Every cent in the total came from the agent itself.
    pub fn cost_is_exact(&self) -> bool {
        self.cost_estimated_usd == 0.0
    }
}

/// What the live agent says about itself: commands, MCP servers, modes, exact context usage.
/// Empty until the agent reports it (the Claude process starts with the first message).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentInfo {
    /// Slash commands and skills (replaced by every report).
    pub commands: Vec<SlashCommand>,
    /// Commands that only work in the agent's own terminal.
    pub terminal_only: Vec<String>,
    /// `None` = the agent has not reported its MCP servers.
    pub mcp: Option<Vec<McpServerInfo>>,
    pub modes: Vec<ModeInfo>,
    pub current_mode: Option<String>,
    /// Exact usage and breakdown when the agent gave one.
    pub context: Option<ContextReport>,
    /// What the running driver can do (all false while no process runs).
    pub caps: AgentCaps,
}

/// Context window occupancy of the last turn (approximate: prompt + output tokens of the last
/// usage event over the window the agent reported).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContextUsage {
    pub used_tokens: u64,
    pub window_tokens: u64,
    /// 0.0 ..= 100.0
    pub percent: f32,
}

// ---------------------------------------------------------------------------
// Effects
// ---------------------------------------------------------------------------

/// What changed in a state transition (OR-ed together when updates are coalesced).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Changed {
    pub messages: bool,
    pub status: bool,
    pub plan: bool,
    pub approvals: bool,
    pub usage: bool,
    pub rate_limits: bool,
    /// Commands / MCP servers / modes / exact context report.
    pub info: bool,
    /// Thread list metadata (title, archived, pinned, created, deleted).
    pub list: bool,
    /// The `queued` messages of the thread changed.
    pub queue: bool,
    /// A Claude sub-agent started, did something or ended.
    pub subagents: bool,
}

impl Changed {
    pub fn any(&self) -> bool {
        self.messages
            || self.status
            || self.plan
            || self.approvals
            || self.usage
            || self.rate_limits
            || self.info
            || self.list
            || self.queue
            || self.subagents
    }

    pub fn merge(&mut self, o: Changed) {
        self.messages |= o.messages;
        self.status |= o.status;
        self.plan |= o.plan;
        self.approvals |= o.approvals;
        self.usage |= o.usage;
        self.rate_limits |= o.rate_limits;
        self.info |= o.info;
        self.list |= o.list;
        self.queue |= o.queue;
        self.subagents |= o.subagents;
    }
}

/// One `tool_runs` row.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolRunWrite {
    pub tool_id: String,
    pub kind: String,
    pub title: String,
    pub input_json: String,
    pub result_summary: Option<String>,
    pub ok: Option<bool>,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
}

/// One `messages` row (+ its `tool_runs`). Already redacted.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageWrite {
    pub seq: u32,
    pub role: Role,
    pub created_ms: i64,
    pub content_json: String,
    pub usage_json: Option<String>,
    pub cost: Option<MessageCost>,
    pub tool_runs: Vec<ToolRunWrite>,
}

/// One `approvals` row (insert when `decision` is `None`, update when it is set).
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalWrite {
    pub request_id: String,
    pub tool: String,
    pub detail: String,
    pub decision: Option<String>,
    pub decided_ms: Option<i64>,
}

/// Most refusals kept per turn (all of them are counted in [`crate::state::ThreadState::policy_denied_total`]).
pub const MAX_POLICY_DENIALS: usize = 50;

/// A request the driver refused on its own (read-only mode, credentials), nothing asked of the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyDenial {
    pub tool: String,
    pub command: String,
    pub reason: String,
    pub blocked: bool,
}

/// A record the runtime must persist (batched by the writer thread).
#[derive(Debug, Clone, PartialEq)]
pub enum Persist {
    Message(MessageWrite),
    Plan(String),
    Approval(ApprovalWrite),
    Status(ThreadStatus),
    Session(String),
    Title(String),
    /// The whole pending queue of the thread (already redacted).
    Queue(Vec<QueuedMessage>),
    /// Drop every stored message with `seq` and above (rewind to a message).
    Truncate(u32),
    /// Whether the next turn must seed a fresh agent session with the surviving history.
    Reseed(bool),
}

/// Result of a transition.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Effects {
    pub changed: Changed,
    pub persist: Vec<Persist>,
}

impl Effects {
    pub fn merge(&mut self, o: Effects) {
        self.changed.merge(o.changed);
        self.persist.extend(o.persist);
    }
}

// ---------------------------------------------------------------------------
// Cost policy
// ---------------------------------------------------------------------------

/// How agent-reported costs are interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostPolicy {
    /// Claude Code's `total_cost_usd` is the running total of the **process**: each `Usage`
    /// carries the total so far, so the per-message cost is the difference with the previous
    /// total (the baseline resets whenever the process is restarted). ACP drivers already emit
    /// increments. Set to `false` if a CLI version turns out to report per-turn costs.
    pub claude_cumulative: bool,
}

impl Default for CostPolicy {
    fn default() -> Self {
        Self {
            claude_cumulative: true,
        }
    }
}

/// Tokens of the last turn (its assistant message) and what it cost when the agent said so.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TurnTokens {
    pub input: u64,
    pub output: u64,
    pub cache_create: u64,
    pub cache_read: u64,
    pub cost_usd: Option<f64>,
    /// The cost came from the agent (not from the price table).
    pub cost_exact: bool,
}

impl TurnTokens {
    /// Billable input side: fresh input plus cache writes (cache reads are almost free).
    pub fn billable_input(&self) -> u64 {
        self.input + self.cache_create
    }
}
