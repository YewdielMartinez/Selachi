//! Claude Code driver: one persistent `claude -p` process per thread, speaking
//! `stream-json` in both directions.
//!
//! # Verified facts (Claude Code 2.1.312, Windows)
//!
//! * Command: `claude -p --input-format stream-json --output-format stream-json --verbose`
//!   (`claude --help`; `--output-format stream-json` needs `--verbose`).
//! * User message on stdin, one JSON object per line (verified live):
//!   `{"type":"user","message":{"role":"user","content":[{"type":"text","text":"..."}]}}`
//!   (docs: <https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode>).
//! * `--permission-mode` accepts `acceptEdits | auto | bypassPermissions | default |
//!   dontAsk | plan` (`manual` is an alias of `default`).
//! * Output lines are `system` (`init`, `hook_*`, `commands_changed`, ...),
//!   `stream_event` (only with `--include-partial-messages`), `assistant`, `user`
//!   (tool results), `rate_limit_event` and a final `result` per turn with `usage`
//!   and `total_cost_usd`. See `tests/fixtures/claude_basic.jsonl` (recorded live).
//! * Approvals: `--permission-prompt-tool stdio` makes the CLI emit
//!   `{"type":"control_request","request_id":..,"request":{"subtype":"can_use_tool",
//!   "tool_name":..,"input":{..},"tool_use_id":..}}` and wait for
//!   `{"type":"control_response","response":{"subtype":"success","request_id":..,
//!   "response":{"behavior":"allow","updatedInput":{..}}}}` (or `behavior":"deny"` +
//!   `message`). The flag/subtype exist in the shipped binary; the JSON shapes come
//!   from the Agent SDK protocol (not live-tested here to avoid spending quota).
//! * "Always allow" is native: `approve_with(.., Always)` adds `updatedPermissions:
//!   [{"type":"addRules","rules":[{"toolName":..}],"behavior":"allow","destination":"session"}]`
//!   to the allow response (SDK `PermissionResult` / `PermissionUpdate`, docs:
//!   <https://code.claude.com/docs/en/agent-sdk/typescript>; the shipped binary validates the
//!   field). Whole-tool rule, this session only, nothing written to settings files.
//!
//! # Interrupt
//!
//! `interrupt()` sends `{"type":"control_request","request_id":..,"request":
//! {"subtype":"interrupt"}}` (Agent SDK: the turn then ends with a `result` whose
//! subtype is `error_during_execution` and the session stays usable). That is
//! mapped to `Status(Done)`, not an error. If the process is wedged, `shutdown()`
//! closes stdin and then kills the whole process tree (`taskkill /T /F`); a killed
//! thread can be resumed with `resume_session`.
//!
//! # Windows
//!
//! `claude` is usually an npm `.cmd` shim; [`crate::proc::command_for`] resolves the
//! real `claude.exe` the shim points to (falling back to std's `.cmd` handling) and
//! always spawns with `CREATE_NO_WINDOW`.
//!
//! # Structured questions
//!
//! `AskUserQuestion` also arrives as a `can_use_tool` request, but its input is a questionnaire
//! (`{questions: [{question, header, options, multiSelect}]}`, see the tool's JSON schema) and
//! the answer goes in the allow response's `updatedInput.answers`: an object mapping each
//! question text to the chosen label(s), with `", "` between the labels of a `multiSelect`
//! answer. [`AgentDriver::answer`] writes that response (the CLI still validates the input).


use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::Value;

use crate::types::*;

/// An open `can_use_tool` request: what we need to answer it later.
#[derive(Debug, Clone)]
pub(super) struct PendingRequest {
    pub(super) tool: String,
    pub(super) input: Value,
}

pub(super) type Pending = Arc<Mutex<HashMap<String, PendingRequest>>>;

/// What a `control_request` of ours asked, to read its `control_response`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReqKind {
    Context,
    McpStatus,
    McpAction,
    SetMode,
}

pub(super) type Reqs = Arc<Mutex<HashMap<String, ReqKind>>>;

/// The permission modes the picker offers for Claude (`--permission-mode` names).
pub const CLAUDE_MODES: [(&str, &str, &str); 3] = [
    (
        "default",
        "Preguntar",
        "Pide permiso antes de editar o ejecutar",
    ),
    (
        "acceptEdits",
        "Aceptar ediciones",
        "Edita archivos sin preguntar",
    ),
    (
        "plan",
        "Solo lectura (plan)",
        "Investiga y planea; no cambia nada",
    ),
];

/// The `--permission-mode` name of a pill, `None` for `Full` (that is a launch flag, not a mode
/// that can be switched to later).
pub fn mode_name(mode: PermissionMode) -> Option<&'static str> {
    match mode {
        PermissionMode::Ask => Some("default"),
        PermissionMode::AcceptEdits => Some("acceptEdits"),
        PermissionMode::ReadOnly => Some("plan"),
        PermissionMode::Full => None,
    }
}

mod args;
mod driver;
mod parse;

#[cfg(test)]
mod tests;

pub use args::build_args;
pub(crate) use args::user_message_json;
pub use driver::ClaudeDriver;
pub use parse::{tool_kind, tool_title, ClaudeParser};
