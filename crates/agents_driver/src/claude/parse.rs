use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::proc::truncate;
use crate::types::*;

use super::{CLAUDE_MODES, Pending, PendingRequest, ReqKind, Reqs};

// ---------------------------------------------------------------------------
// Tool mapping
// ---------------------------------------------------------------------------

/// Map a Claude Code tool name to a normalized [`ToolKind`].
pub fn tool_kind(name: &str) -> ToolKind {
    match name {
        "Read" => ToolKind::Read,
        "Grep" | "Glob" | "ToolSearch" => ToolKind::Search,
        "Edit" | "MultiEdit" | "NotebookEdit" => ToolKind::Edit,
        "Write" => ToolKind::Write,
        "Bash" | "PowerShell" | "BashOutput" | "KillShell" => ToolKind::Command,
        "WebFetch" | "WebSearch" => ToolKind::Web,
        "Task" | "Agent" => ToolKind::Task,
        other => ToolKind::Other(other.to_string()),
    }
}

fn str_field<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// One-line human title for a tool call.
pub fn tool_title(name: &str, input: &Value) -> String {
    let pick = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| str_field(input, k))
            .map(str::to_string)
    };
    let t = match name {
        "Read" | "Edit" | "MultiEdit" | "Write" => pick(&["file_path"]),
        "NotebookEdit" => pick(&["notebook_path"]),
        "Bash" | "PowerShell" => pick(&["command"]),
        "Grep" | "Glob" => pick(&["pattern"]),
        "WebFetch" => pick(&["url"]),
        "WebSearch" => pick(&["query"]),
        "Task" | "Agent" => pick(&["description", "prompt"]),
        _ => None,
    };
    truncate(&t.unwrap_or_else(|| name.to_string()), 200)
}

fn approval_detail(tool: &str, input: &Value) -> String {
    match tool {
        "Bash" | "PowerShell" | "Read" | "Edit" | "MultiEdit" | "Write" | "NotebookEdit"
        | "Grep" | "Glob" | "WebFetch" | "WebSearch" => tool_title(tool, input),
        // The questionnaire is parsed and rendered by the UI: keep the whole input (the state
        // truncates it much later, at 32 kB for this tool only).
        "AskUserQuestion" => input.to_string(),
        _ => truncate(&input.to_string(), 300),
    }
}

fn todo_plan(input: &Value) -> Option<Vec<(String, TaskState)>> {
    let todos = input.get("todos")?.as_array()?;
    Some(
        todos
            .iter()
            .filter_map(|t| {
                let text = str_field(t, "content")?.to_string();
                let state = match str_field(t, "status") {
                    Some("completed") => TaskState::Done,
                    Some("in_progress") => TaskState::InProgress,
                    _ => TaskState::Pending,
                };
                Some((text, state))
            })
            .collect(),
    )
}

/// Longest sub-agent text / final result the driver keeps (the chat state trims again).
const SUB_TEXT_MAX: usize = 4000;

/// `tool_use_result` of a finished Task call (`totalTokens`, `totalDurationMs`,
/// `totalToolUseCount`), with its final message taken from the result content.
fn task_totals(tur: Option<&Value>, content: &Value) -> Option<SubAgentEvent> {
    let t = tur?.as_object()?;
    let tokens = t.get("totalTokens").and_then(Value::as_u64);
    let duration_ms = t.get("totalDurationMs").and_then(Value::as_u64);
    let tool_uses = t
        .get("totalToolUseCount")
        .and_then(Value::as_u64)
        .map(|n| n as u32);
    if tokens.is_none() && duration_ms.is_none() && tool_uses.is_none() {
        return None;
    }
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| str_field(p, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    let text = text.trim();
    Some(SubAgentEvent::Totals {
        tokens,
        duration_ms,
        tool_uses,
        result: (!text.is_empty()).then(|| truncate(text, SUB_TEXT_MAX)),
    })
}

fn result_summary(content: &Value) -> String {
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| str_field(p, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    truncate(text.trim(), 300)
}

/// Names in an array of strings or of `{name}` objects.
fn names_of(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|x| match x {
            Value::String(s) => Some(s.trim_start_matches('/').to_string()),
            _ => str_field(x, "name").map(|s| s.trim_start_matches('/').to_string()),
        })
        .collect()
}

/// `{name, status, tools?, error?}` of an MCP server row (`init.mcp_servers`, `mcp_status`).
fn mcp_server(v: &Value) -> Option<McpServerInfo> {
    let name = str_field(v, "name")?.to_string();
    Some(McpServerInfo {
        name,
        status: str_field(v, "status").unwrap_or("unknown").to_string(),
        tools: v
            .get("tools")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|t| match t {
                        Value::String(s) => Some(s.clone()),
                        _ => str_field(t, "name").map(str::to_string),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        error: str_field(v, "error").map(|e| truncate(e, 200)),
    })
}

/// `<local-command-stdout>..</local-command-stdout>` wrappers removed.
fn strip_local_tags(s: &str) -> String {
    let mut out = s.to_string();
    for tag in [
        "<local-command-stdout>",
        "</local-command-stdout>",
        "<local-command-stderr>",
        "</local-command-stderr>",
    ] {
        out = out.replace(tag, "");
    }
    out.trim().to_string()
}

fn window_mins(name: &str) -> Option<u64> {
    match name {
        "five_hour" => Some(300),
        "seven_day" | "seven_day_opus" | "seven_day_sonnet" => Some(10_080),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Parser (pure: line in, events out)
// ---------------------------------------------------------------------------

/// Stateful line parser for the Claude Code `stream-json` output. Tolerant by
/// design: unknown message types/fields are ignored, malformed lines are logged.
pub struct ClaudeParser {
    /// `(message id, "text"|"thinking")` blocks already delivered as deltas, so the
    /// complete `assistant` message does not repeat them.
    streamed: HashSet<(String, &'static str)>,
    cur_msg: String,
    session_announced: bool,
    pending: Pending,
    interrupted: Arc<AtomicBool>,
    reqs: Reqs,
    terminal_only: Vec<String>,
    skills: HashSet<String>,
}

impl Default for ClaudeParser {
    fn default() -> Self {
        Self::new(Pending::default(), Arc::default())
    }
}

impl ClaudeParser {
    pub(super) fn new(pending: Pending, interrupted: Arc<AtomicBool>) -> Self {
        Self {
            streamed: HashSet::new(),
            cur_msg: String::new(),
            session_announced: false,
            pending,
            interrupted,
            reqs: Reqs::default(),
            terminal_only: Vec::new(),
            skills: HashSet::new(),
        }
    }

    pub(super) fn with_reqs(mut self, reqs: Reqs) -> Self {
        self.reqs = reqs;
        self
    }

    /// Parse one stdout line into zero or more events.
    pub fn parse_line(&mut self, line: &str) -> Vec<AgentEvent> {
        let line = line.trim();
        if line.is_empty() {
            return Vec::new();
        }
        let v: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                log::debug!(
                    "claude: non-JSON stdout line ({e}): {}",
                    truncate(line, 120)
                );
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        match str_field(&v, "type") {
            Some("system") => self.on_system(&v, &mut out),
            Some("stream_event") => self.on_stream_event(&v, &mut out),
            Some("assistant") => self.on_assistant(&v, &mut out),
            Some("user") => self.on_user(&v, &mut out),
            Some("result") => self.on_result(&v, &mut out),
            Some("rate_limit_event") => self.on_rate_limit(&v, &mut out),
            Some("control_request") => self.on_control_request(&v, &mut out),
            Some("control_response") => self.on_control_response(&v, &mut out),
            Some("control_cancel_request") => {
                if let Some(id) = str_field(&v, "request_id") {
                    self.pending.lock().remove(id);
                }
            }
            _ => {}
        }
        out
    }

    fn on_system(&mut self, v: &Value, out: &mut Vec<AgentEvent>) {
        match str_field(v, "subtype") {
            Some("init") if !self.session_announced => {
                let Some(id) = str_field(v, "session_id") else {
                    return;
                };
                self.session_announced = true;
                out.push(AgentEvent::SessionStarted {
                    session_id: id.to_string(),
                    model: str_field(v, "model").map(str::to_string),
                });
                self.skills = names_of(v.get("skills")).into_iter().collect();
                self.terminal_only = names_of(v.get("terminal_slash_commands"));
                out.push(self.commands_event(v.get("slash_commands")));
                if let Some(arr) = v.get("mcp_servers").and_then(Value::as_array) {
                    out.push(AgentEvent::McpServers {
                        servers: arr.iter().filter_map(mcp_server).collect(),
                    });
                }
                out.push(AgentEvent::Modes {
                    modes: CLAUDE_MODES
                        .iter()
                        .map(|(id, label, d)| ModeInfo {
                            id: (*id).into(),
                            label: (*label).into(),
                            description: Some((*d).into()),
                        })
                        .collect(),
                    current: str_field(v, "permissionMode").map(str::to_string),
                });
            }
            Some("commands_changed") => out.push(self.commands_event(v.get("commands"))),
            // What a local slash command (`/cost`, `/context`...) printed.
            Some("local_command") => {
                if let Some(t) = str_field(v, "content").map(strip_local_tags) {
                    if !t.trim().is_empty() {
                        out.push(AgentEvent::CommandOutput { text: t });
                    }
                }
            }
            _ => {}
        }
    }

    fn commands_event(&self, list: Option<&Value>) -> AgentEvent {
        let mut commands = Vec::new();
        for item in list.and_then(Value::as_array).into_iter().flatten() {
            let (name, desc, hint) = match item {
                Value::String(n) => (n.clone(), String::new(), None),
                Value::Object(_) => (
                    str_field(item, "name").unwrap_or_default().to_string(),
                    str_field(item, "description")
                        .unwrap_or_default()
                        .to_string(),
                    str_field(item, "argumentHint")
                        .or_else(|| str_field(item, "argument_hint"))
                        .filter(|h| !h.is_empty())
                        .map(str::to_string),
                ),
                _ => continue,
            };
            let name = name.trim_start_matches('/').to_string();
            if name.is_empty() || commands.iter().any(|c: &SlashCommand| c.name == name) {
                continue;
            }
            let origin = if self.skills.contains(&name) {
                CommandOrigin::Skill
            } else if name.contains(':') || name.starts_with("mcp__") {
                CommandOrigin::Plugin
            } else {
                CommandOrigin::Custom
            };
            let source = match name.split_once(':') {
                Some((plugin, _)) if origin == CommandOrigin::Plugin => {
                    CommandSource::Plugin(plugin.to_string())
                }
                _ => CommandSource::Agent,
            };
            commands.push(SlashCommand {
                name,
                description: desc,
                hint,
                origin,
                source,
                model_invocable: true,
            });
        }
        AgentEvent::Commands {
            commands,
            terminal_only: self.terminal_only.clone(),
        }
    }

    fn on_control_response(&mut self, v: &Value, out: &mut Vec<AgentEvent>) {
        let Some(resp) = v.get("response") else {
            return;
        };
        let Some(id) = str_field(resp, "request_id") else {
            return;
        };
        let Some(kind) = self.reqs.lock().remove(id) else {
            return;
        };
        if str_field(resp, "subtype") == Some("error") {
            let reason = str_field(resp, "error").unwrap_or("error").to_string();
            let what = match kind {
                ReqKind::Context => "context",
                ReqKind::McpStatus | ReqKind::McpAction => "mcp",
                ReqKind::SetMode => "mode",
            };
            out.push(AgentEvent::ControlFailed {
                what: what.into(),
                reason: truncate(&reason, 300),
            });
            return;
        }
        let body = resp.get("response").unwrap_or(&Value::Null);
        match kind {
            ReqKind::Context => {
                let g =
                    |a: &str, b: &str| body.get(a).or_else(|| body.get(b)).and_then(Value::as_u64);
                if let (Some(used), Some(max)) = (
                    g("totalTokens", "total_tokens"),
                    g("maxTokens", "max_tokens"),
                ) {
                    let mut categories: Vec<(String, u64)> = body
                        .get("categories")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|c| {
                            Some((
                                str_field(c, "name")?.to_string(),
                                c.get("tokens")?.as_u64()?,
                            ))
                        })
                        .filter(|(_, t)| *t > 0)
                        .collect();
                    categories.sort_by_key(|a| std::cmp::Reverse(a.1));
                    out.push(AgentEvent::Context(ContextReport {
                        used,
                        max,
                        categories,
                    }));
                }
            }
            ReqKind::McpStatus => {
                if let Some(arr) = body.get("mcpServers").and_then(Value::as_array) {
                    out.push(AgentEvent::McpServers {
                        servers: arr.iter().filter_map(mcp_server).collect(),
                    });
                }
            }
            // Reconnect / toggle answer with an empty body; the host asks for the status again.
            ReqKind::McpAction => {}
            ReqKind::SetMode => out.push(AgentEvent::Modes {
                modes: Vec::new(),
                current: str_field(body, "mode").map(str::to_string),
            }),
        }
    }

    fn on_stream_event(&mut self, v: &Value, out: &mut Vec<AgentEvent>) {
        if !v.get("parent_tool_use_id").is_none_or(Value::is_null) {
            return; // sub-agent stream
        }
        let Some(ev) = v.get("event") else { return };
        match str_field(ev, "type") {
            Some("message_start") => {
                self.cur_msg = ev
                    .pointer("/message/id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
            }
            Some("content_block_delta") => {
                let Some(d) = ev.get("delta") else { return };
                match str_field(d, "type") {
                    Some("text_delta") => {
                        if let Some(t) = str_field(d, "text") {
                            self.streamed.insert((self.cur_msg.clone(), "text"));
                            out.push(AgentEvent::Text {
                                text: t.to_string(),
                                delta: true,
                            });
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(t) = str_field(d, "thinking") {
                            self.streamed.insert((self.cur_msg.clone(), "thinking"));
                            out.push(AgentEvent::Thinking {
                                text: t.to_string(),
                                delta: true,
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn on_assistant(&mut self, v: &Value, out: &mut Vec<AgentEvent>) {
        let msg = v.get("message").unwrap_or(&Value::Null);
        let msg_id = str_field(msg, "id").unwrap_or_default().to_string();
        let parent = str_field(v, "parent_tool_use_id").map(str::to_string);
        let is_sub = parent.is_some();
        if let Some(parent) = &parent {
            self.sub_usage(parent, msg, &msg_id, out);
        }
        let Some(blocks) = msg.get("content").and_then(Value::as_array) else {
            return;
        };
        for b in blocks {
            match str_field(b, "type") {
                Some("text") if is_sub => {
                    if let (Some(parent), Some(t)) = (&parent, str_field(b, "text")) {
                        out.push(AgentEvent::SubAgent {
                            parent_id: parent.clone(),
                            event: SubAgentEvent::Text {
                                text: truncate(t, SUB_TEXT_MAX),
                            },
                        });
                    }
                }
                Some("text") if !is_sub => {
                    if !self.streamed.contains(&(msg_id.clone(), "text")) {
                        if let Some(t) = str_field(b, "text") {
                            out.push(AgentEvent::Text {
                                text: t.to_string(),
                                delta: false,
                            });
                        }
                    }
                }
                Some("thinking") if !is_sub => {
                    if !self.streamed.contains(&(msg_id.clone(), "thinking")) {
                        if let Some(t) = str_field(b, "thinking").filter(|t| !t.is_empty()) {
                            out.push(AgentEvent::Thinking {
                                text: t.to_string(),
                                delta: false,
                            });
                        }
                    }
                }
                Some("tool_use") => {
                    let (Some(id), Some(name)) = (str_field(b, "id"), str_field(b, "name")) else {
                        continue;
                    };
                    let input = b.get("input").cloned().unwrap_or(Value::Null);
                    if let Some(parent) = &parent {
                        out.push(AgentEvent::SubAgent {
                            parent_id: parent.clone(),
                            event: SubAgentEvent::ToolCall {
                                id: id.to_string(),
                                kind: tool_kind(name),
                                name: name.to_string(),
                                title: tool_title(name, &input),
                                input_json: input.clone(),
                            },
                        });
                    }
                    out.push(AgentEvent::ToolCall {
                        id: id.to_string(),
                        kind: tool_kind(name),
                        title: tool_title(name, &input),
                        input_json: input.clone(),
                    });
                    if name == "TodoWrite" {
                        if let Some(tasks) = todo_plan(&input) {
                            out.push(AgentEvent::Plan { tasks });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn on_user(&mut self, v: &Value, out: &mut Vec<AgentEvent>) {
        let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) else {
            return;
        };
        let parent = str_field(v, "parent_tool_use_id");
        for b in blocks {
            if str_field(b, "type") == Some("tool_result") {
                if let Some(id) = str_field(b, "tool_use_id") {
                    let ok = !b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                    let content = b.get("content").unwrap_or(&Value::Null);
                    if let Some(parent) = parent {
                        out.push(AgentEvent::SubAgent {
                            parent_id: parent.to_string(),
                            event: SubAgentEvent::ToolResult {
                                id: id.to_string(),
                                ok,
                                summary: result_summary(content),
                            },
                        });
                    }
                    out.push(AgentEvent::ToolResult {
                        id: id.to_string(),
                        ok,
                        summary: result_summary(content),
                    });
                    // the closing summary of a Task call (its own result, not a sub-agent's tool)
                    if let Some(totals) = task_totals(v.get("tool_use_result"), content) {
                        out.push(AgentEvent::SubAgent {
                            parent_id: id.to_string(),
                            event: totals,
                        });
                    }
                }
            }
        }
    }

    /// Usage of a sub-agent API message, once per message id (the CLI repeats the message, and its
    /// usage, once per content block).
    fn sub_usage(&mut self, parent: &str, msg: &Value, msg_id: &str, out: &mut Vec<AgentEvent>) {
        let Some(u) = msg.get("usage") else { return };
        if !msg_id.is_empty() && !self.streamed.insert((msg_id.to_string(), "sub_usage")) {
            return;
        }
        let g = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
        out.push(AgentEvent::SubAgent {
            parent_id: parent.to_string(),
            event: SubAgentEvent::Usage {
                model: str_field(msg, "model").map(str::to_string),
                input: g("input_tokens"),
                output: g("output_tokens"),
                cache_create: g("cache_creation_input_tokens"),
                cache_read: g("cache_read_input_tokens"),
            },
        });
    }

    fn on_result(&mut self, v: &Value, out: &mut Vec<AgentEvent>) {
        self.streamed.clear();
        if let Some(u) = v.get("usage") {
            let g = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            let context_window = v
                .get("modelUsage")
                .and_then(Value::as_object)
                .and_then(|m| {
                    m.values()
                        .filter_map(|e| e.get("contextWindow")?.as_u64())
                        .max()
                });
            out.push(AgentEvent::Usage {
                input: g("input_tokens"),
                output: g("output_tokens"),
                cache_create: g("cache_creation_input_tokens"),
                cache_read: g("cache_read_input_tokens"),
                cost_usd: v.get("total_cost_usd").and_then(Value::as_f64),
                context_window,
            });
        }
        let was_interrupted = self.interrupted.swap(false, Ordering::SeqCst);
        let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false);
        let status = if was_interrupted || !is_error {
            AgentStatus::Done
        } else {
            let msg = str_field(v, "result")
                .filter(|s| !s.is_empty())
                .or_else(|| str_field(v, "subtype"))
                .unwrap_or("error");
            AgentStatus::Error(truncate(msg, 300))
        };
        out.push(AgentEvent::Status(status));
    }

    fn on_rate_limit(&mut self, v: &Value, out: &mut Vec<AgentEvent>) {
        let Some(wins) = v
            .pointer("/rate_limit_info/unifiedWindows")
            .and_then(Value::as_object)
        else {
            return;
        };
        let mut windows: Vec<RateWindow> = wins
            .iter()
            .filter_map(|(name, w)| {
                Some(RateWindow {
                    name: name.clone(),
                    used_percent: w.get("utilization")?.as_f64()? * 100.0,
                    window_mins: window_mins(name),
                    resets_at: w.get("resetsAt").and_then(Value::as_i64),
                })
            })
            .collect();
        windows.sort_by(|a, b| a.name.cmp(&b.name));
        if !windows.is_empty() {
            out.push(AgentEvent::RateLimits { windows });
        }
    }

    fn on_control_request(&mut self, v: &Value, out: &mut Vec<AgentEvent>) {
        let Some(req) = v.get("request") else { return };
        if str_field(req, "subtype") != Some("can_use_tool") {
            return;
        }
        let (Some(rid), Some(tool)) = (str_field(v, "request_id"), str_field(req, "tool_name"))
        else {
            return;
        };
        let input = req.get("input").cloned().unwrap_or_else(|| json!({}));
        let detail = approval_detail(tool, &input);
        self.pending.lock().insert(
            rid.to_string(),
            PendingRequest {
                tool: tool.to_string(),
                input,
            },
        );
        out.push(AgentEvent::ApprovalRequest {
            id: rid.to_string(),
            tool: tool.to_string(),
            detail,
        });
        out.push(AgentEvent::Status(AgentStatus::WaitingForInput));
    }
}
