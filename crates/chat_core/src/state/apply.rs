use agents_driver::{
    AgentEvent, AgentKind, AgentStatus, ContextReport, McpServerInfo, ModeInfo, RateWindow,
    SlashCommand, TaskState, ToolKind,
};
use agents_svc::{Agent as PriceAgent, TokenCounts};
use serde_json::Value;

use crate::limit;
use crate::model::{CostSource, Role, ThreadStatus};

use super::persist::{message_write, redact_text, truncate_chars, truncate_input};
use super::types::*;
use super::{Stream, ThreadState, ToolLoc};

impl ThreadState {
    // ----- agent side ------------------------------------------------------

    /// Fold one agent event.
    pub fn apply(&mut self, ev: AgentEvent, now_ms: i64) -> Effects {
        let fx = match ev {
            AgentEvent::SessionStarted { session_id, model } => {
                self.apply_session_started(session_id, model)
            }
            AgentEvent::Text { text, delta } => self.apply_text(text, delta, now_ms),
            AgentEvent::Thinking { text, delta } => self.apply_thinking(text, delta, now_ms),
            AgentEvent::ToolCall {
                id,
                kind,
                title,
                input_json,
            } => {
                let mut fx = Effects::default();
                if kind == ToolKind::Task {
                    // the sub-agent starts here (its tools arrive as `SubAgent` events)
                    fx.changed.subagents = self.subagents.task_call(&id, &input_json, None, now_ms);
                }
                fx.merge(self.apply_tool_call(id, kind, title, input_json, now_ms));
                fx
            }
            AgentEvent::ToolResult { id, ok, summary } => {
                let closed = self.subagents.task_result(&id, ok, &summary, now_ms);
                let mut fx = self.apply_tool_result(id, ok, summary, now_ms);
                fx.changed.subagents |= closed;
                fx
            }
            AgentEvent::SubAgent { parent_id, event } => {
                let mut fx = Effects::default();
                fx.changed.subagents = self.subagents.apply(&parent_id, event, now_ms);
                fx
            }
            AgentEvent::Plan { tasks } => self.apply_plan(tasks),
            AgentEvent::ApprovalRequest { id, tool, detail } => {
                self.apply_approval_request(id, tool, detail, now_ms)
            }
            AgentEvent::Usage {
                input,
                output,
                cache_create,
                cache_read,
                cost_usd,
                context_window,
            } => self.apply_usage(
                MessageUsage {
                    input,
                    output,
                    cache_create,
                    cache_read,
                },
                cost_usd,
                context_window,
                now_ms,
            ),
            AgentEvent::RateLimits { windows } => self.apply_rate_limits(windows, now_ms),
            AgentEvent::Status(s) => self.apply_status(s, now_ms),
            AgentEvent::PolicyDenied {
                tool,
                command,
                reason,
                blocked,
            } => self.apply_policy_denied(tool, command, reason, blocked, now_ms),
            AgentEvent::TurnEnded { stop_reason } => self.apply_turn_ended(stop_reason),
            // The model catalogue is for the picker, not for the transcript.
            AgentEvent::Models { .. } => Effects::default(),
            AgentEvent::Commands {
                commands,
                terminal_only,
            } => self.apply_commands(commands, terminal_only),
            AgentEvent::McpServers { servers } => self.apply_mcp_servers(servers),
            AgentEvent::Modes { modes, current } => self.apply_modes(modes, current),
            AgentEvent::Context(report) => self.apply_context(report),
            AgentEvent::CommandOutput { text } => self.add_system_message(&text, now_ms),
            AgentEvent::ControlFailed { what, reason } => {
                self.apply_control_failed(what, reason, now_ms)
            }
            AgentEvent::Exited { code } => self.apply_exited(code, now_ms),
        };
        self.bump(&fx);
        fx
    }

    fn apply_session_started(&mut self, session_id: String, model: Option<String>) -> Effects {
        let mut fx = Effects::default();
        if self.session_id.as_deref() != Some(&session_id) {
            self.session_id = Some(session_id.clone());
            fx.persist.push(Persist::Session(session_id));
        }
        if model.is_some() {
            self.model = model;
        }
        fx.changed.status = true;
        fx
    }

    fn apply_text(&mut self, text: String, delta: bool, now_ms: i64) -> Effects {
        let mut fx = Effects::default();
        let i = self.ensure_open(now_ms);
        let blocks = &mut self.messages[i].blocks;
        if delta && self.stream == Some(Stream::Text) {
            if let Some(Block::Text { text: t }) = blocks.last_mut() {
                t.push_str(&text);
            } else {
                blocks.push(Block::Text { text });
            }
        } else {
            blocks.push(Block::Text { text });
        }
        self.stream = if delta { Some(Stream::Text) } else { None };
        fx.changed.messages = true;
        fx
    }

    fn apply_thinking(&mut self, text: String, delta: bool, now_ms: i64) -> Effects {
        let mut fx = Effects::default();
        let i = self.ensure_open(now_ms);
        let blocks = &mut self.messages[i].blocks;
        if delta && self.stream == Some(Stream::Thinking) {
            if let Some(Block::Thinking(t)) = blocks.last_mut() {
                t.text.push_str(&text);
            } else {
                blocks.push(Block::Thinking(ThinkingBlock {
                    text,
                    collapsed: true,
                }));
            }
        } else {
            blocks.push(Block::Thinking(ThinkingBlock {
                text,
                collapsed: true,
            }));
        }
        self.stream = if delta { Some(Stream::Thinking) } else { None };
        fx.changed.messages = true;
        fx
    }

    fn apply_tool_call(
        &mut self,
        id: String,
        kind: ToolKind,
        title: String,
        input: Value,
        now_ms: i64,
    ) -> Effects {
        let mut fx = Effects::default();
        self.on_tool_call(id, kind, title, input, now_ms);
        fx.changed.messages = true;
        fx
    }

    fn apply_tool_result(&mut self, id: String, ok: bool, summary: String, now_ms: i64) -> Effects {
        let mut fx = Effects::default();
        if let Some(run) = self.run_mut(&id) {
            run.status = if ok {
                ToolStatus::Ok
            } else {
                ToolStatus::Failed
            };
            run.summary = Some(summary);
            run.finished_ms = Some(now_ms);
            fx.changed.messages = true;
        } else {
            log::debug!("chat_core: result for unknown tool call {id}");
        }
        fx
    }

    fn apply_plan(&mut self, tasks: Vec<(String, TaskState)>) -> Effects {
        let mut fx = Effects::default();
        let plan = Plan {
            items: tasks
                .into_iter()
                .map(|(text, state)| PlanItem { text, state })
                .collect(),
        };
        if self.plan.as_ref() != Some(&plan) {
            let json = serde_json::to_string(&Plan {
                items: plan
                    .items
                    .iter()
                    .map(|i| PlanItem {
                        text: redact_text(&i.text),
                        state: i.state,
                    })
                    .collect(),
            })
            .unwrap_or_else(|_| "{\"items\":[]}".into());
            self.plan = Some(plan);
            fx.persist.push(Persist::Plan(json));
            fx.changed.plan = true;
        }
        fx
    }

    fn apply_approval_request(
        &mut self,
        id: String,
        tool: String,
        detail: String,
        now_ms: i64,
    ) -> Effects {
        let mut fx = Effects::default();
        let i = self.ensure_open(now_ms);
        self.stream = None;
        // The questionnaire is JSON the UI parses: keep the whole input (the driver no longer
        // clips it); every other approval keeps its short one-line detail.
        let cap = if tool == "AskUserQuestion" { 32_000 } else { 2000 };
        let detail = truncate_chars(&detail, cap);
        fx.persist.push(Persist::Approval(ApprovalWrite {
            request_id: id.clone(),
            tool: tool.clone(),
            detail: redact_text(&detail),
            decision: None,
            decided_ms: None,
        }));
        self.messages[i].blocks.push(Block::Approval(ApprovalRow {
            request_id: id,
            tool,
            detail,
            state: ApprovalState::Pending,
            received_ms: now_ms,
            decided_ms: None,
        }));
        fx.changed.messages = true;
        fx.changed.approvals = true;
        fx
    }

    fn apply_usage(
        &mut self,
        u: MessageUsage,
        cost_usd: Option<f64>,
        context_window: Option<u64>,
        now_ms: i64,
    ) -> Effects {
        let mut fx = Effects::default();
        self.on_usage(u, cost_usd, context_window, now_ms, &mut fx);
        fx
    }

    fn apply_rate_limits(&mut self, windows: Vec<RateWindow>, now_ms: i64) -> Effects {
        let mut fx = Effects::default();
        for w in windows {
            match self.rate_limits.iter_mut().find(|x| x.name == w.name) {
                Some(slot) => *slot = w,
                None => self.rate_limits.push(w),
            }
        }
        fx.changed.rate_limits = true;
        // A window at 100 % is a limit even before a turn fails; a lower one clears nothing.
        if let Some(hit) = limit::detect_rate_windows(&self.agent, &self.rate_limits, now_ms) {
            fx.merge(self.note_limit(Some(hit)));
        }
        fx
    }

    fn apply_status(&mut self, s: AgentStatus, now_ms: i64) -> Effects {
        let mut fx = Effects::default();
        match s {
            AgentStatus::Working => {
                self.error = None;
                self.limit = None;
                fx.merge(self.set_status(ThreadStatus::Working, None));
            }
            AgentStatus::WaitingForInput => {
                fx.merge(self.set_status(ThreadStatus::WaitingForInput, None))
            }
            AgentStatus::Done => {
                fx.changed.subagents = self.subagents.close_running(now_ms);
                fx.merge(self.finalize_open(now_ms));
                fx.merge(self.set_status(ThreadStatus::Done, None));
            }
            AgentStatus::Error(msg) => {
                fx.changed.subagents = self.subagents.close_running(now_ms);
                fx.merge(self.finalize_open(now_ms));
                let hit = limit::detect_error(&self.agent, &msg, now_ms);
                fx.merge(self.set_status(ThreadStatus::Error, Some(msg)));
                fx.merge(self.note_limit(hit));
            }
        }
        fx
    }

    fn apply_policy_denied(
        &mut self,
        tool: String,
        command: String,
        reason: String,
        blocked: bool,
        now_ms: i64,
    ) -> Effects {
        let mut fx = Effects::default();
        let i = self.ensure_open(now_ms);
        self.stream = None;
        self.policy_denied_total = self.policy_denied_total.saturating_add(1);
        if self.policy_denials.len() >= MAX_POLICY_DENIALS {
            self.policy_denials.remove(0);
        }
        self.policy_denials.push(PolicyDenial {
            tool: tool.clone(),
            command: truncate_chars(&command, 2000),
            reason: reason.clone(),
            blocked,
        });
        let detail = truncate_chars(
            &format!(
                "{command}
{reason}"
            ),
            2000,
        );
        let request_id = format!(
            "denied-{}-{}",
            self.messages[i].seq, self.policy_denied_total
        );
        fx.persist.push(Persist::Approval(ApprovalWrite {
            request_id: request_id.clone(),
            tool: tool.clone(),
            detail: redact_text(&detail),
            decision: Some("denied".into()),
            decided_ms: Some(now_ms),
        }));
        self.messages[i].blocks.push(Block::Approval(ApprovalRow {
            request_id,
            tool,
            detail,
            state: ApprovalState::Denied,
            received_ms: now_ms,
            decided_ms: Some(now_ms),
        }));
        fx.changed.messages = true;
        fx.changed.approvals = true;
        fx
    }

    fn apply_turn_ended(&mut self, stop_reason: String) -> Effects {
        let mut fx = Effects::default();
        self.stop_reason = Some(stop_reason);
        fx.changed.status = true;
        fx
    }

    fn apply_commands(
        &mut self,
        commands: Vec<SlashCommand>,
        terminal_only: Vec<String>,
    ) -> Effects {
        let mut fx = Effects::default();
        self.info.commands = commands;
        self.info.terminal_only = terminal_only;
        fx.changed.info = true;
        fx
    }

    fn apply_mcp_servers(&mut self, servers: Vec<McpServerInfo>) -> Effects {
        let mut fx = Effects::default();
        self.info.mcp = Some(servers);
        fx.changed.info = true;
        fx
    }

    fn apply_modes(&mut self, modes: Vec<ModeInfo>, current: Option<String>) -> Effects {
        let mut fx = Effects::default();
        if !modes.is_empty() {
            self.info.modes = modes;
        }
        if current.is_some() {
            self.info.current_mode = current;
        }
        fx.changed.info = true;
        fx
    }

    fn apply_context(&mut self, report: ContextReport) -> Effects {
        let mut fx = Effects::default();
        // The agent's own number beats the approximation from the last usage event.
        if report.max > 0 {
            self.context = Some(ContextUsage {
                used_tokens: report.used,
                window_tokens: report.max,
                percent: (report.used as f64 / report.max as f64 * 100.0).min(100.0) as f32,
            });
            self.context_window = Some(report.max);
            fx.changed.usage = true;
        }
        self.info.context = Some(report);
        fx.changed.info = true;
        fx
    }

    fn apply_control_failed(&mut self, what: String, reason: String, now_ms: i64) -> Effects {
        let what = match what.as_str() {
            "mcp" => "consultar los servidores MCP",
            "context" => "consultar el contexto",
            "mode" => "cambiar el modo",
            other => other,
        };
        self.add_system_message(&format!("No se pudo {what}: {reason}"), now_ms)
    }

    fn apply_exited(&mut self, code: Option<i32>, now_ms: i64) -> Effects {
        let mut fx = Effects::default();
        fx.changed.subagents = self.subagents.close_running(now_ms);
        fx.merge(self.finalize_open(now_ms));
        if self.status.is_busy() {
            let msg = match code {
                Some(c) => format!("El agente terminó inesperadamente (código {c})"),
                None => "El agente terminó inesperadamente".to_string(),
            };
            fx.merge(self.set_status(ThreadStatus::Error, Some(msg)));
        }
        fx
    }

    /// Close the open assistant message (turn end / close / driver exit): running tools become
    /// `Cancelled`, pending approvals `Expired`, and the message is queued for persistence.
    pub fn finalize_open(&mut self, now_ms: i64) -> Effects {
        let mut fx = Effects::default();
        self.stream = None;
        let Some(i) = self.open.take() else { return fx };
        let m = &mut self.messages[i];
        m.streaming = false;
        for b in &mut m.blocks {
            match b {
                Block::Explored(g) => {
                    for r in &mut g.runs {
                        cancel_run(r, now_ms);
                    }
                }
                Block::Command(r) | Block::Tool(r) => cancel_run(r, now_ms),
                Block::Approval(a) if a.state == ApprovalState::Pending => {
                    a.state = ApprovalState::Expired;
                    a.decided_ms = Some(now_ms);
                    fx.persist.push(Persist::Approval(ApprovalWrite {
                        request_id: a.request_id.clone(),
                        tool: a.tool.clone(),
                        detail: redact_text(&a.detail),
                        decision: Some("expired".into()),
                        decided_ms: Some(now_ms),
                    }));
                    fx.changed.approvals = true;
                }
                _ => {}
            }
        }
        let empty = m.blocks.is_empty() && m.usage.is_none();
        if empty {
            // Nothing was produced: drop the placeholder instead of persisting an empty bubble.
            if i + 1 == self.messages.len() {
                self.messages.pop();
            }
        } else {
            fx.persist.push(Persist::Message(self.write_of(i)));
        }
        fx.changed.messages = true;
        self.bump(&fx);
        fx
    }

    // ----- internals -------------------------------------------------------

    fn ensure_open(&mut self, now_ms: i64) -> usize {
        if let Some(i) = self.open {
            return i;
        }
        let seq = self.messages.len() as u32;
        self.messages.push(Message {
            seq,
            role: Role::Assistant,
            created_ms: now_ms,
            blocks: Vec::new(),
            usage: None,
            cost: None,
            attachments: Vec::new(),
            checkpoint: None,
            streaming: true,
        });
        let i = self.messages.len() - 1;
        self.open = Some(i);
        i
    }

    fn run_mut(&mut self, id: &str) -> Option<&mut ToolRun> {
        let loc = *self.tool_index.get(id)?;
        match self.messages.get_mut(loc.msg)?.blocks.get_mut(loc.block)? {
            Block::Explored(g) => g.runs.get_mut(loc.run?),
            Block::Command(r) | Block::Tool(r) => Some(r),
            _ => None,
        }
    }

    fn on_tool_call(
        &mut self,
        id: String,
        kind: ToolKind,
        title: String,
        input: Value,
        now_ms: i64,
    ) {
        let input = truncate_input(&input);
        if let Some(run) = self.run_mut(&id) {
            // A repeated announcement (ACP updates): refresh instead of duplicating.
            run.title = title;
            if !input.is_null() {
                run.input = input;
            }
            return;
        }
        let class = classify(&kind, &title);
        let run = ToolRun {
            id: id.clone(),
            kind,
            class,
            title,
            input,
            status: ToolStatus::Running,
            summary: None,
            started_ms: now_ms,
            finished_ms: None,
        };
        let mi = self.ensure_open(now_ms);
        self.stream = None;
        let blocks = &mut self.messages[mi].blocks;
        let loc = if class.is_explore() {
            // Join the last Explored group, looking through collapsed thinking blocks.
            let target = blocks
                .iter_mut()
                .enumerate()
                .rev()
                .find(|(_, b)| !matches!(b, Block::Thinking(_)))
                .and_then(|(bi, b)| match b {
                    Block::Explored(g) => Some((bi, g)),
                    _ => None,
                });
            match target {
                Some((bi, g)) => {
                    g.runs.push(run);
                    ToolLoc {
                        msg: mi,
                        block: bi,
                        run: Some(g.runs.len() - 1),
                    }
                }
                None => {
                    blocks.push(Block::Explored(ExploreGroup { runs: vec![run] }));
                    ToolLoc {
                        msg: mi,
                        block: blocks.len() - 1,
                        run: Some(0),
                    }
                }
            }
        } else {
            blocks.push(if class == ToolClass::Command {
                Block::Command(run)
            } else {
                Block::Tool(run)
            });
            ToolLoc {
                msg: mi,
                block: blocks.len() - 1,
                run: None,
            }
        };
        self.tool_index.insert(id, loc);
    }

    fn on_usage(
        &mut self,
        u: MessageUsage,
        reported: Option<f64>,
        window: Option<u64>,
        now_ms: i64,
        fx: &mut Effects,
    ) {
        // Which message gets the usage: the open turn, else the last assistant message.
        let (idx, was_open) = match self.open {
            Some(i) => (i, true),
            None => match self
                .messages
                .iter()
                .rposition(|m| m.role == Role::Assistant)
            {
                Some(i) => (i, false),
                None => (self.ensure_open(now_ms), true),
            },
        };
        let cost = self.cost_of(u, reported);
        let m = &mut self.messages[idx];
        let mu = m.usage.get_or_insert_with(MessageUsage::default);
        mu.input += u.input;
        mu.output += u.output;
        mu.cache_create += u.cache_create;
        mu.cache_read += u.cache_read;
        if let Some(c) = cost {
            m.cost = Some(match m.cost {
                Some(prev) => MessageCost {
                    usd: prev.usd + c.usd,
                    source: if prev.source == CostSource::Reported
                        && c.source == CostSource::Reported
                    {
                        CostSource::Reported
                    } else {
                        CostSource::Estimated
                    },
                },
                None => c,
            });
        }
        self.usage.input += u.input;
        self.usage.output += u.output;
        self.usage.cache_create += u.cache_create;
        self.usage.cache_read += u.cache_read;
        if let Some(c) = cost {
            match c.source {
                CostSource::Reported => self.usage.cost_reported_usd += c.usd,
                CostSource::Estimated => self.usage.cost_estimated_usd += c.usd,
            }
        }
        if window.is_some() {
            self.context_window = window;
        }
        if let Some(w) = self.context_window.filter(|w| *w > 0) {
            let used = u.input + u.cache_create + u.cache_read + u.output;
            self.context = Some(ContextUsage {
                used_tokens: used,
                window_tokens: w,
                percent: ((used as f64 / w as f64) * 100.0).clamp(0.0, 100.0) as f32,
            });
        }
        fx.changed.usage = true;
        fx.changed.messages = true;
        if !was_open {
            fx.persist.push(Persist::Message(self.write_of(idx)));
        }
    }

    /// Cost of one usage event: the agent's figure when it gave one, else the price table.
    fn cost_of(&mut self, u: MessageUsage, reported: Option<f64>) -> Option<MessageCost> {
        if let Some(total) = reported {
            let usd =
                if matches!(self.agent, AgentKind::ClaudeCode) && self.policy.claude_cumulative {
                    let d = if total >= self.claude_last_total {
                        total - self.claude_last_total
                    } else {
                        total
                    };
                    self.claude_last_total = total;
                    d
                } else {
                    total
                };
            return Some(MessageCost {
                usd,
                source: CostSource::Reported,
            });
        }
        let agent = match self.agent {
            AgentKind::ClaudeCode => PriceAgent::Claude,
            AgentKind::Codex => PriceAgent::Codex,
            AgentKind::OpenCode => PriceAgent::OpenCode,
            AgentKind::Acp { .. } => return None,
        };
        let model = self.model.as_deref()?;
        let tokens = TokenCounts {
            input: u.input,
            output: u.output,
            cache_create: u.cache_create,
            cache_create_1h: 0,
            cache_read: u.cache_read,
        };
        let usd = self.pricing.cost(agent, model, &tokens)?;
        Some(MessageCost {
            usd,
            source: CostSource::Estimated,
        })
    }

    /// Build the (redacted) persistence record of `messages[i]`.
    /// The assistant message still being written, ready to store (`None` between turns).
    pub(crate) fn open_message_write(&self) -> Option<MessageWrite> {
        let i = self.open?;
        (!self.messages.get(i)?.blocks.is_empty()).then(|| self.write_of(i))
    }

    pub(crate) fn write_of(&self, i: usize) -> MessageWrite {
        message_write(&self.messages[i])
    }
}

fn cancel_run(r: &mut ToolRun, now_ms: i64) {
    if r.status == ToolStatus::Running {
        r.status = ToolStatus::Cancelled;
        r.finished_ms = Some(now_ms);
    }
}
