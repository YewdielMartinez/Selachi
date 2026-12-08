//! Subagent profiles (PLAN section 21.3): the data model, the TOML reader / writer, validation,
//! clamping against the Delegación limits, the "final prompt" preview and the starter templates.
//! Pure (no gpui): everything here is unit-tested.
//!
//! # File format (must stay aligned with `agent_harness`'s parser)
//!
//! One profile per file: `%APPDATA%\Selachi\agents\*.toml` (global) and
//! `<project>\.selachi\agents\*.toml` (per project, versionable). Flat keys:
//!
//! ```toml
//! name = "Revisor de seguridad"          # required; unique per scope
//! description = "Busca vulnerabilidades"
//! agent = "claude"                       # claude | codex | opencode | gemini | agy | acp:<command>
//! model = "opus"                         # optional
//! effort = "high"                        # optional: low | medium | high | xhigh | max
//! permission = "read-only"               # read-only | ask | accept-edits  (never above Delegación)
//! worktree = false
//! timeout = 900                          # seconds (a "15m" / "90s" string is also read)
//! budget_tokens = 200000                 # billable tokens of one run
//! allowed_tools = ["Read", "Grep"]       # if the agent supports it
//! denied_tools = ["Bash"]
//! approvals = "allowlist"                # optional: ask | allowlist | auto (never above Delegación)
//! allowed_commands = ["cargo *"]         # optional: shell commands approved on their own (allowlist)
//! context_files = ["docs/PLAN.md"]       # project-relative; attached to the prompt
//! output_format = "text"                 # text | json | diff
//! category = "principal"                 # optional: principal | especializado (list grouping)
//! write_scope = ["crates/api/**"]        # optional globs relative to the project; empty = no limit
//! checks = ["cargo check --workspace"]   # optional commands Selachi runs after the task
//! memory = false                         # optional: attach <project>/.selachi/memory/<slug>.md
//! instructions = """
//! Markdown: the system prompt or prefix.
//! """
//! ```
//!
//! Unknown keys are an error, exactly like the harness (`deny_unknown_fields`): a typo must not silently
//! drop a restriction. `output_schema` (json only) is kept on round trips.

mod context;
mod effective;
mod store;
mod toml;
mod validate;

#[cfg(test)]
mod tests;

pub use context::*;
pub use effective::*;
pub use store::*;
pub use toml::*;
pub use validate::*;

/// Agents a profile can name (`acp:<command>` is also accepted).
pub const AGENT_IDS: [&str; 5] = ["claude", "codex", "opencode", "gemini", "agy"];
/// Reasoning efforts.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// Spanish label of a reasoning effort (the value stored in the file stays the raw one).
pub fn effort_label(effort: &str) -> &str {
    match effort {
        "low" => "Bajo",
        "medium" => "Medio",
        "high" => "Alto",
        "xhigh" => "Muy alto",
        "max" => "Máximo",
        other => other,
    }
}
/// Permissions a profile may ask for (`full` can never be delegated).
pub const PERMISSIONS: [&str; 3] = ["read-only", "ask", "accept-edits"];
/// Profile categories (only for grouping; a profile without one is "otros").
pub const CATEGORIES: [&str; 2] = ["principal", "especializado"];
/// Output formats.
pub const OUTPUT_FORMATS: [&str; 3] = ["text", "json", "diff"];
/// Approval modes, from the most careful to the most permissive (a profile can only lower
/// `[delegation] approvals`).
pub const APPROVAL_MODES: [&str; 3] = ["ask", "allowlist", "auto"];
/// Most `allowed_commands` a profile can list.
pub const MAX_ALLOWED_COMMANDS: usize = 200;
/// Longest instructions text.
pub const MAX_INSTRUCTIONS: usize = 32_000;
/// Most context files one profile can attach.
pub const MAX_CONTEXT_FILES: usize = 32;
/// Most `checks` commands one profile can list.
pub const MAX_CHECKS: usize = 20;
/// Longest `checks` command.
pub const MAX_CHECK_CHARS: usize = 500;

/// Where a profile file lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// `%APPDATA%\Selachi\agents`.
    Global,
    /// `<project>\.selachi\agents`.
    Project,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Scope::Global => "Global",
            Scope::Project => "Proyecto",
        }
    }
}

/// A subagent profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub description: String,
    pub agent: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: String,
    pub worktree: bool,
    /// Seconds.
    pub timeout: Option<u64>,
    pub budget_tokens: Option<u64>,
    pub instructions: String,
    pub allowed_tools: Vec<String>,
    pub denied_tools: Vec<String>,
    /// `ask | allowlist | auto`; `None` = inherit `[delegation] approvals`.
    pub approvals: Option<String>,
    /// Glob patterns of shell commands approved on their own when the mode is `allowlist`.
    pub allowed_commands: Vec<String>,
    pub context_files: Vec<String>,
    pub output_format: String,
    /// JSON Schema file (relative to the profile file's folder); only with `output_format = "json"`.
    pub output_schema: Option<String>,
    /// `principal | especializado`; only groups the profile in the lists.
    pub category: Option<String>,
    /// Project-relative globs the task may write to; empty = no limit.
    pub write_scope: Vec<String>,
    /// Commands Selachi runs after the task (the first failure fails it); empty = none.
    pub checks: Vec<String>,
    /// Attach `<project>/.selachi/memory/<slug>.md` as context when it exists.
    pub memory: bool,
    /// `wait_for_background` as the file says it (`None` = not written: the harness default, true).
    /// Not in the form; kept on round trips.
    pub wait_for_background: Option<bool>,
    /// `agent_preamble` as the file says it (`None` = not written: true). Kept on round trips.
    pub agent_preamble: Option<bool>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            agent: "claude".into(),
            model: None,
            effort: None,
            permission: "read-only".into(),
            worktree: false,
            timeout: None,
            budget_tokens: None,
            instructions: String::new(),
            allowed_tools: Vec::new(),
            denied_tools: Vec::new(),
            approvals: None,
            allowed_commands: Vec::new(),
            context_files: Vec::new(),
            output_format: "text".into(),
            output_schema: None,
            category: None,
            write_scope: Vec::new(),
            checks: Vec::new(),
            memory: false,
            wait_for_background: None,
            agent_preamble: None,
        }
    }
}
