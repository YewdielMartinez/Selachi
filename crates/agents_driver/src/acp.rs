//! Agent Client Protocol (ACP) client: JSON-RPC 2.0 over the agent's stdio, one JSON
//! object per line. Works with OpenCode (`opencode acp`, see [`crate::opencode`]), Gemini CLI
//! and any other ACP agent. Spec: <https://agentclientprotocol.com>.
//!
//! # What is implemented (protocol version 1)
//!
//! * `initialize` with `clientCapabilities{fs{readTextFile,writeTextFile}, terminal:false}`.
//! * `session/new {cwd, mcpServers:[]}`; with [`ThreadConfig::resume_session`]: `session/resume`
//!   when the agent advertises `sessionCapabilities.resume`, else `session/load` (the replayed
//!   history is swallowed), else a fresh session.
//! * Model / effort / mode selection right after the session exists, one request at a time:
//!   `session/set_config_option` (`model`, `thought_level`, `mode`) when the agent lists such config
//!   options, else `session/set_model` / `session/set_mode`. `ReadOnly` selects the agent mode `plan`,
//!   `AcceptEdits` the mode `accept-edits` when offered. The effort goes to the `thought_level` option
//!   (Antigravity; see [`crate::antigravity`]), clamped to the levels of the selected model.
//! * `session/prompt` (text content block), one prompt in flight; further `send`s queue and are
//!   dispatched when the previous prompt returns.
//! * `session/update` -> [`AgentEvent`]: `agent_message_chunk` -> `Text` delta,
//!   `agent_thought_chunk` -> `Thinking` delta, `tool_call` / `tool_call_update` -> `ToolCall` /
//!   `ToolResult` (kind mapping in [`tool_kind`]), `plan` -> `Plan`, `usage_update` (context size
//!   and cumulative cost) folded into the turn's `Usage`. `user_message_chunk`,
//!   `available_commands_update`, `current_mode_update`, `config_option_update` are ignored.
//! * `session/prompt` response: `stopReason` -> `Status(Done)` (`refusal` -> `Error`), the optional
//!   `usage{inputTokens,outputTokens,thoughtTokens,cachedReadTokens,cachedWriteTokens}` -> `Usage`
//!   (thinking tokens are added to `output`; `cost_usd` is the increment of the agent's cumulative
//!   `usage_update.cost` when it is in USD).
//! * `session/request_permission` -> `ApprovalRequest` (or auto-answered, see
//!   [`PermissionMode`]); [`AgentDriver::approve`] picks the `allow_once` / `reject_once` option,
//!   [`AcpDriver::approve_always`] the `allow_always` one. Cancelling the turn answers every open
//!   request with `outcome: cancelled`, as the spec requires.
//! * `session/cancel` for [`AgentDriver::interrupt`].
//! * Client methods: `fs/read_text_file` (absolute path **inside the thread's cwd only**, optional
//!   `line` / `limit`, 8 MiB cap) and `fs/write_text_file` (inside cwd; surfaces an
//!   `ApprovalRequest` unless the mode is `Full`, or the same path was just approved through a
//!   `session/request_permission`, which is what OpenCode does for its edit tool). Everything else
//!   (`terminal/*`, ...) is answered with `-32601`.
//!
//! Not implemented: terminals, `authenticate` (agents that require it surface an `Error` status
//! naming the auth methods), MCP servers (an empty list is sent), non-text prompt content.
//!
//! The protocol logic lives in [`AcpSession`], a pure state machine (messages in, events and
//! outgoing messages out, plus the file reads/writes above); [`AcpDriver`] only moves lines
//! between the child process and the session, like [`crate::codex::CodexDriver`].

mod driver;
mod permission;
mod protocol;
mod session;

#[cfg(test)]
mod tests;

pub use driver::{AcpCommand, AcpDriver};
pub use protocol::{
    parse_models, split_command, tool_kind, Step, MAX_READ_BYTES, PROTOCOL_VERSION,
};
pub use session::AcpSession;
