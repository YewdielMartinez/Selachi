//! Core, UI-agnostic types shared by every agent driver.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Which agent backend a thread talks to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AgentKind {
    ClaudeCode,
    Codex,
    /// OpenCode (`opencode acp`, Agent Client Protocol over stdio; see [`crate::opencode`]).
    OpenCode,
    /// Any Agent Client Protocol agent (Gemini CLI, ...). `command` is the
    /// executable (and optional leading args, double quotes group a path with spaces)
    /// that speaks ACP over stdio, e.g. `"C:/Program Files/x/gemini.exe" --acp`.
    Acp {
        command: String,
    },
}

/// UI-level permission pill. Each driver maps it to its CLI's native knobs.
///
/// | Mode        | Claude Code                                        | Codex (`approvalPolicy` / `sandbox`)     | ACP / OpenCode                                         |
/// |-------------|----------------------------------------------------|------------------------------------------|--------------------------------------------------------|
/// | Ask         | `--permission-mode default` + stdio prompts        | `untrusted` / `workspace-write`          | every `session/request_permission` is surfaced         |
/// | AcceptEdits | `--permission-mode acceptEdits` + stdio prompts    | `on-request` / `workspace-write`         | edit/delete/move auto-allowed (once), the rest surfaced |
/// | Full        | `--dangerously-skip-permissions`                   | `never` / `danger-full-access`           | everything auto-allowed (once), nothing surfaced       |
/// | ReadOnly    | `--permission-mode plan` + stdio prompts           | `on-request` / `read-only`               | agent mode `plan` if offered; edit/execute auto-rejected |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum PermissionMode {
    #[default]
    Ask,
    AcceptEdits,
    Full,
    ReadOnly,
}

/// Process-level options of [`crate::spawn_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpawnOpts {
    /// Raw Windows `HANDLE` (as an integer) of a Job Object owned by the host
    /// (`proc_svc::JobGroup::raw_handle`). The agent process is created suspended, assigned to
    /// the job and then resumed, so it and every descendant are members from the start. The
    /// handle is never closed here. Ignored off Windows; an assignment failure is logged, never
    /// an error (rationale in the `job` module source).
    pub job: Option<usize>,
}

/// Answer to an [`AgentEvent::ApprovalRequest`] (see [`AgentDriver::approve_with`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ApprovalDecision {
    Allow,
    Deny,
    /// Allow now and ask the agent to remember the grant for the rest of the session, using the
    /// protocol's native mechanism (ACP `allow_always`, Codex `acceptForSession`, Claude
    /// `updatedPermissions` with destination `session`).
    Always,
}

impl ApprovalDecision {
    /// `true` for `Allow` and `Always`.
    pub fn allows(self) -> bool {
        self != Self::Deny
    }
}

/// Effort levels shared by Claude Code (`--effort`) and the Antigravity CLI (`agy --effort`, or its
/// ACP `thought_level` option), low to high.
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// One model an agent offers (from Codex `model/list` or ACP `session/new`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// What to pass back as the model (`--model`, `thread/start.model`, `session/set_model`).
    pub id: String,
    /// Human name (`GPT-5.6 Luna`).
    pub label: String,
    /// Efforts this model supports (empty = unknown or not selectable).
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
    /// What the agent says about the model beyond its name (OpenCode: context, price). Empty when
    /// the agent does not tell.
    #[serde(default)]
    pub detail: ModelDetail,
}

/// Facts about a model shown under its name in a picker. Every field is optional: an agent that
/// does not report one leaves it empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDetail {
    /// Context window in tokens.
    #[serde(default)]
    pub context: Option<u64>,
    /// No charge for input and output (OpenCode `cost` zero).
    #[serde(default)]
    pub free: bool,
    /// Price per million tokens, ready to show (`$0.10 / $0.50 por M`).
    #[serde(default)]
    pub price: Option<String>,
    /// The provider reports the model as beta.
    #[serde(default)]
    pub beta: bool,
}

/// Does this backend take a reasoning effort at all? (The UI hides the effort pill otherwise.)
pub fn supports_effort(kind: &AgentKind) -> bool {
    match kind {
        AgentKind::ClaudeCode | AgentKind::Codex => true,
        AgentKind::OpenCode => false,
        AgentKind::Acp { command } => is_antigravity(command),
    }
}

/// `agy` / `antigravity` (the Antigravity CLI), by the executable stem of the first token of a
/// command line (a double-quoted path may contain spaces).
pub fn is_antigravity(command: &str) -> bool {
    let c = command.trim_start();
    let first = match c.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(""),
        None => c.split_whitespace().next().unwrap_or(""),
    };
    let stem = first
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = stem.trim_end_matches(".exe").trim_end_matches(".cmd");
    stem == "agy" || stem == "antigravity"
}

/// Everything needed to start (or resume) one chat thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadConfig {
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// Reasoning effort (`low | medium | high | xhigh | max`, see [`EFFORT_LEVELS`]). `None` = the
    /// agent's own default. Claude: `--effort`; Codex: `turn/start.effort` (`max` -> `xhigh`);
    /// ACP agents that are the Antigravity CLI (`agy`): the `thought_level` session option (`max` ->
    /// `xhigh`, clamped to the model's levels); ignored by the rest.
    #[serde(default)]
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
    /// Claude: `--resume <session_id>`. Codex: `thread/resume` with this thread id.
    pub resume_session: Option<String>,
    /// Extra CLI args appended verbatim (Claude: after our flags; Codex: after `app-server`).
    pub extra_args: Vec<String>,
    /// Environment of the agent process, on top of the inherited one: `(name, Some(value))` sets,
    /// `(name, None)` removes (a stale value inherited from the host must not reach the agent).
    #[serde(default)]
    pub env: Vec<(String, Option<String>)>,
}

impl ThreadConfig {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            model: None,
            effort: None,
            permission_mode: PermissionMode::default(),
            resume_session: None,
            extra_args: Vec::new(),
            env: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolKind {
    Read,
    Search,
    Edit,
    Write,
    Command,
    Web,
    Task,
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TaskState {
    Pending,
    InProgress,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentStatus {
    /// A turn is running.
    Working,
    /// The agent is blocked on the user (e.g. an approval).
    WaitingForInput,
    /// The turn finished; the agent is idle and ready for the next message.
    Done,
    Error(String),
}

/// One usage window (session / weekly / ...), as reported by the CLI itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RateWindow {
    /// Stable name: `five_hour`, `seven_day` (Claude) or `primary` / `secondary` (Codex).
    pub name: String,
    /// 0.0 ..= 100.0
    pub used_percent: f64,
    pub window_mins: Option<u64>,
    /// Unix seconds.
    pub resets_at: Option<i64>,
}

/// Which folder or plugin a discovered command comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum CommandSource {
    /// Reported by the agent itself (its built-ins and its own list).
    #[default]
    Agent,
    /// The user's folders (`~/.claude`, `~/.codex/prompts`, `~/.config/opencode`).
    User,
    /// The project folder, or one of its parents up to the repository root.
    Project,
    /// An installed plugin, by its name.
    Plugin(String),
}

/// Where a slash command comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum CommandOrigin {
    /// Built into the agent (`/compact`, `/context`...).
    #[default]
    Builtin,
    /// A skill (`.claude/skills/<name>/SKILL.md`, a plugin's skill).
    Skill,
    /// A custom command (`.claude/commands/*.md`, an ACP agent's `available_commands`).
    Custom,
    /// A plugin or MCP prompt (`/plugin:cmd`, `/mcp__server__prompt`).
    Plugin,
}

/// One slash command the agent reports (or that was discovered on disk before it starts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommand {
    /// Without the leading `/`.
    pub name: String,
    pub description: String,
    /// What the argument looks like (`<file>`), when the agent says.
    pub hint: Option<String>,
    pub origin: CommandOrigin,
    /// Where it comes from, for the palette's groups (`Usuario`, `Proyecto`, `Plugin: x`).
    #[serde(default)]
    pub source: CommandSource,
    /// `false` when the skill says `disable-model-invocation: true`: only the user runs it.
    #[serde(default = "yes")]
    pub model_invocable: bool,
}

fn yes() -> bool {
    true
}

impl SlashCommand {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        origin: CommandOrigin,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            hint: None,
            origin,
            source: CommandSource::Agent,
            model_invocable: true,
        }
    }
}

/// One MCP server of the agent session and how its connection stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerInfo {
    pub name: String,
    /// What the agent reports: `connected`, `failed`, `pending`, `needs-auth`, `disabled`...
    pub status: String,
    pub tools: Vec<String>,
    /// Failure text when the agent gives one.
    pub error: Option<String>,
}

/// A mode the agent offers (ACP `availableModes`, Claude's permission modes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeInfo {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
}

/// Context window occupancy as the agent reports it (not an estimate of ours).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextReport {
    pub used: u64,
    pub max: u64,
    /// Per category (`System prompt`, `Messages`...), largest first, when the agent breaks it down.
    pub categories: Vec<(String, u64)>,
}

/// What a driver can do on request (the UI disables what is not here and says why).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AgentCaps {
    /// Ask for the exact context window usage ([`ControlRequest::ContextUsage`]).
    pub context_usage: bool,
    /// MCP status / reconnect / toggle.
    pub mcp: bool,
    /// Change the mode of the running session without restarting it ([`ControlRequest::SetMode`]).
    pub live_mode: bool,
}

/// A request to the running agent that is not a user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlRequest {
    /// Claude `get_context_usage`.
    ContextUsage,
    /// Claude `mcp_status`.
    McpStatus,
    /// Claude `mcp_reconnect`.
    McpReconnect(String),
    /// Claude `mcp_toggle`.
    McpToggle { server: String, enabled: bool },
    /// Claude `set_permission_mode` (the CLI's own mode name), ACP `session/set_mode` (mode id).
    SetMode(String),
}

/// What one sub-agent did (see [`AgentEvent::SubAgent`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SubAgentEvent {
    ToolCall {
        id: String,
        kind: ToolKind,
        /// The Claude tool name (`Read`, `Bash`, `Task`...).
        name: String,
        title: String,
        input_json: serde_json::Value,
    },
    ToolResult {
        id: String,
        ok: bool,
        summary: String,
    },
    /// A complete text message of the sub-agent.
    Text { text: String },
    /// Usage of one sub-agent API message (already de-duplicated per message).
    Usage {
        model: Option<String>,
        input: u64,
        output: u64,
        cache_create: u64,
        cache_read: u64,
    },
    /// The closing summary the CLI attaches to the result of the `Task` call itself
    /// (`tool_use_result`): totals and the full final message. `parent_id` is the Task call.
    Totals {
        tokens: Option<u64>,
        duration_ms: Option<u64>,
        tool_uses: Option<u32>,
        result: Option<String>,
    },
}

/// Normalized event stream, identical for every backend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AgentEvent {
    SessionStarted {
        session_id: String,
        model: Option<String>,
    },
    /// `delta == true`: append to the current message. `false`: complete text of a message.
    Text {
        text: String,
        delta: bool,
    },
    Thinking {
        text: String,
        delta: bool,
    },
    ToolCall {
        id: String,
        kind: ToolKind,
        title: String,
        input_json: serde_json::Value,
    },
    ToolResult {
        id: String,
        ok: bool,
        summary: String,
    },
    Plan {
        tasks: Vec<(String, TaskState)>,
    },
    /// Something a Claude sub-agent (a `Task` / `Agent` tool call) did. `parent_id` is the
    /// `tool_use` id of that call (the stream's `parent_tool_use_id`). Sent **in addition to** the
    /// plain `ToolCall` / `ToolResult` the transcript already gets, so the agent map can tell which
    /// sub-agent each tool call belongs to.
    SubAgent {
        parent_id: String,
        event: SubAgentEvent,
    },
    /// Answer with [`AgentDriver::approve`] using `id`.
    ApprovalRequest {
        id: String,
        tool: String,
        detail: String,
    },
    /// Token usage **increment** (sum them per thread). `input` excludes cache reads.
    Usage {
        input: u64,
        output: u64,
        cache_create: u64,
        cache_read: u64,
        /// Claude only: `total_cost_usd` as reported by the CLI at the end of the turn.
        cost_usd: Option<f64>,
        context_window: Option<u64>,
    },
    /// Subscription/rate-limit windows pushed by the CLI (no estimation).
    RateLimits {
        windows: Vec<RateWindow>,
    },
    Status(AgentStatus),
    /// The models the agent offers (Codex `model/list`, ACP `session/new`). Informational: the
    /// chat core ignores it; [`crate::probe_models`] and the model picker use it.
    Models {
        models: Vec<ModelInfo>,
        current: Option<String>,
    },
    /// The driver answered a request of the agent by itself and refused it: the permission mode
    /// (read-only never runs a command that is not a plain inspection, never edits) or a credentials
    /// file. Nothing was asked of the user. Shown, logged and counted by the host, so a refusal never
    /// goes unnoticed.
    PolicyDenied {
        /// The agent's label for the request (`bash`, `write_text_file`...).
        tool: String,
        /// What was asked: the command line or the path.
        command: String,
        /// Spanish sentence that starts with the cause (`solo lectura: ...`).
        reason: String,
        /// A hard block (credentials), not just "this mode does not do that".
        blocked: bool,
    },
    /// The slash commands and skills the agent has (Claude `init` / `commands_changed`, ACP
    /// `available_commands_update`). Replaces the previous list.
    Commands {
        commands: Vec<SlashCommand>,
        /// Commands that only work in the agent's own terminal (Claude `terminal_slash_commands`).
        terminal_only: Vec<String>,
    },
    /// The MCP servers of the session (Claude `init.mcp_servers`, answer of `mcp_status`).
    McpServers {
        servers: Vec<McpServerInfo>,
    },
    /// The modes the agent offers and the current one. `modes` empty = unchanged list.
    Modes {
        modes: Vec<ModeInfo>,
        current: Option<String>,
    },
    /// Exact context window usage (Claude `get_context_usage`, ACP `usage_update`).
    Context(ContextReport),
    /// Text a local slash command printed (Claude `system/local_command`, e.g. `/cost`).
    CommandOutput {
        text: String,
    },
    /// A request that [`AgentDriver::control`] sent was refused by the agent.
    ControlFailed {
        what: String,
        reason: String,
    },
    /// A turn ended for a reason other than a normal end: the ACP `stopReason` `cancelled` (when we
    /// did not ask for it), `max_tokens` or `max_turn_requests`. Sent right before `Status(Done)`.
    TurnEnded {
        stop_reason: String,
    },
    /// The agent process exited (stream closed).
    Exited {
        code: Option<i32>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("executable not found: {0}")]
    NotFound(String),
    #[error("agent process is not running")]
    Closed,
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, DriverError>;

/// Control surface of one running agent thread. Events arrive on the receiver
/// returned by [`crate::spawn`]. All methods are non-blocking (they write to the
/// child's stdin); they may be called from any thread.
pub trait AgentDriver: Send {
    /// Send a user message (starts a turn; emits `Status(Working)`).
    fn send(&mut self, text: &str) -> Result<()>;
    /// Abort the current turn but keep the session alive (see each driver for how).
    fn interrupt(&mut self) -> Result<()>;
    /// Answer an [`AgentEvent::ApprovalRequest`].
    fn approve(&mut self, id: &str, allow: bool) -> Result<()>;
    /// Like [`approve`](Self::approve) but with the "always" option. The default maps `Always`
    /// to a plain allow (the caller must then remember the grant itself); every driver in this
    /// crate overrides it with the protocol-native grant.
    fn approve_with(&mut self, id: &str, decision: ApprovalDecision) -> Result<()> {
        self.approve(id, decision.allows())
    }
    /// Denies an approval telling the agent why (`message`, e.g. the user's plan comments). The
    /// default is a plain deny: only Claude Code carries a custom message.
    fn deny_with_message(&mut self, id: &str, message: &str) -> Result<()> {
        let _ = message;
        self.approve_with(id, ApprovalDecision::Deny)
    }
    /// Answers a structured question request (Claude Code `AskUserQuestion`). `answers` maps the
    /// question text to the chosen label(s) or the user's own text. Default: `Unsupported` (the
    /// agent asks questions as plain text or its driver has no such channel).
    fn answer(&mut self, id: &str, answers: &serde_json::Value) -> Result<()> {
        let _ = (id, answers);
        Err(DriverError::Unsupported(
            "this agent does not support structured questions".into(),
        ))
    }
    /// Pid of the agent process, when there is one (the root to attribute / track). Default
    /// `None`; every driver in this crate returns `Some`.
    fn pid(&self) -> Option<u32> {
        None
    }
    /// What [`control`](Self::control) can do for this agent.
    fn caps(&self) -> AgentCaps {
        AgentCaps::default()
    }
    /// A request that is not a user message (context usage, MCP, live mode switch). The answer
    /// arrives as an event ([`AgentEvent::Context`], [`AgentEvent::McpServers`], ...). Default:
    /// `Unsupported`.
    fn control(&mut self, req: ControlRequest) -> Result<()> {
        let _ = req;
        Err(DriverError::Unsupported(
            "this agent does not support that request".into(),
        ))
    }
    /// Stop the process (close stdin, then kill the process tree). Idempotent.
    fn shutdown(&mut self);
}
