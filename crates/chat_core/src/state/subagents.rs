//! The Claude sub-agents of a thread (`Task` / `Agent` tool calls), folded from
//! [`AgentEvent::SubAgent`](agents_driver::AgentEvent::SubAgent) plus the plain `ToolCall` /
//! `ToolResult` of the `Task` call itself.
//!
//! In memory only (a transcript row already persists the call and its result). Everything is
//! bounded: [`MAX_SUBAGENTS`] nodes per thread, [`MAX_TIMELINE`] tool calls per node, and every
//! string is trimmed and redacted before it is stored, so a long run never grows without limit.
//! Pure: no I/O, no clocks (the caller passes `now_ms`), so it is unit-tested from event fixtures.

use std::collections::VecDeque;

use agents_driver::{SubAgentEvent, ToolKind};
use serde_json::Value;

use super::persist::{redact_text, truncate_chars};

/// Sub-agents kept per thread (the oldest finished ones go first).
pub const MAX_SUBAGENTS: usize = 64;
/// Tool calls kept per sub-agent (the oldest go first; [`SubAgentNode::dropped`] counts them).
pub const MAX_TIMELINE: usize = 60;
/// Longest prompt kept.
pub const MAX_PROMPT_CHARS: usize = 4000;
/// Longest short argument of a tool call (`src/foo.rs`, `cargo test`).
pub const MAX_ARGS_CHARS: usize = 120;
/// Longest result kept per tool call.
pub const MAX_TOOL_RESULT_CHARS: usize = 240;
/// Longest final result kept.
pub const MAX_RESULT_CHARS: usize = 4000;
/// Longest assistant text kept (the newest part wins).
pub const MAX_TEXT_CHARS: usize = 4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubStatus {
    Running,
    Done,
    Error,
}

impl SubStatus {
    pub fn is_running(self) -> bool {
        self == SubStatus::Running
    }
}

/// One tool call of a sub-agent.
#[derive(Debug, Clone, PartialEq)]
pub struct SubTool {
    pub id: String,
    /// The Claude tool name (`Read`, `Bash`...).
    pub tool: String,
    /// Short argument (`src/foo.rs`, `cargo test`), redacted and trimmed.
    pub args: String,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
    /// `None` while it runs.
    pub ok: Option<bool>,
    /// Short result, redacted and trimmed.
    pub result: Option<String>,
}

impl SubTool {
    pub fn duration_ms(&self) -> Option<i64> {
        self.finished_ms.map(|f| (f - self.started_ms).max(0))
    }
}

/// One sub-agent.
#[derive(Debug, Clone, PartialEq)]
pub struct SubAgentNode {
    /// The `tool_use` id of the Task call.
    pub id: String,
    /// The sub-agent that spawned this one (`None`: the thread's own agent).
    pub parent: Option<String>,
    /// The call's `description`.
    pub title: String,
    pub subagent_type: Option<String>,
    pub model: Option<String>,
    pub prompt: String,
    pub status: SubStatus,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
    /// Tokens counted from its API messages (cache reads included).
    pub tokens: u64,
    /// The CLI's own total at the end (wins over [`Self::tokens`] when present).
    pub reported_tokens: Option<u64>,
    pub tool_uses: u32,
    pub timeline: VecDeque<SubTool>,
    /// Tool calls that fell out of the timeline.
    pub dropped: u32,
    pub text: String,
    pub result: Option<String>,
    /// The last thing it did was write text (so "Escribiendo…" and not a tool line).
    writing: bool,
}

impl SubAgentNode {
    /// Tokens to show: the CLI's total once it is known.
    pub fn total_tokens(&self) -> u64 {
        self.reported_tokens.unwrap_or(self.tokens)
    }

    /// Milliseconds it has run (so far while running).
    pub fn elapsed_ms(&self, now_ms: i64) -> i64 {
        (self.finished_ms.unwrap_or(now_ms) - self.started_ms).max(0)
    }

    /// What it is doing right now (`Leyendo src/foo.rs`, `Ejecutando cargo test`, `Escribiendo…`),
    /// `None` once it ended.
    pub fn activity(&self) -> Option<String> {
        if !self.status.is_running() {
            return None;
        }
        if let Some(t) = self.timeline.iter().rev().find(|t| t.ok.is_none()) {
            return Some(activity_line(&t.tool, &t.args));
        }
        if self.writing {
            return Some("Escribiendo…".into());
        }
        Some("Pensando…".into())
    }
}

/// `Leyendo src/foo.rs`, `Ejecutando cargo test`... for one tool call.
pub fn activity_line(tool: &str, args: &str) -> String {
    let with = |verb: &str| {
        if args.is_empty() {
            format!("{verb}…")
        } else {
            format!("{verb} {args}")
        }
    };
    match tool {
        "Read" => with("Leyendo"),
        "Edit" | "MultiEdit" | "NotebookEdit" => with("Editando"),
        "Write" => with("Escribiendo"),
        "Bash" | "PowerShell" | "BashOutput" => with("Ejecutando"),
        "KillShell" => "Deteniendo un comando".into(),
        "Grep" => with("Buscando"),
        "Glob" => with("Buscando archivos"),
        "WebFetch" => with("Consultando"),
        "WebSearch" => with("Buscando en la web"),
        "Task" | "Agent" => with("Delegando"),
        "TodoWrite" => "Actualizando tareas".into(),
        other => format!("Usando {other}"),
    }
}

/// First line, redacted, cut to `max` chars; a long path keeps its tail (`…/src/foo.rs`).
fn short_args(s: &str, max: usize) -> String {
    let s = redact_text(s.trim());
    let s = s.lines().next().unwrap_or("").trim();
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    if s.contains(['/', '\\']) && !s.contains(' ') {
        let tail: String = s.chars().skip(n - (max - 1)).collect();
        return format!("…{tail}");
    }
    truncate_chars(s, max)
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// Every sub-agent of a thread, in the order they started.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubAgents {
    nodes: Vec<SubAgentNode>,
}

impl SubAgents {
    pub fn nodes(&self) -> &[SubAgentNode] {
        &self.nodes
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&SubAgentNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// Direct children of a node (`None`: the thread's top-level sub-agents).
    pub fn children_of<'a>(
        &'a self,
        parent: Option<&'a str>,
    ) -> impl Iterator<Item = &'a SubAgentNode> + 'a {
        self.nodes
            .iter()
            .filter(move |n| n.parent.as_deref() == parent)
    }

    /// Some sub-agent still runs.
    pub fn any_running(&self) -> bool {
        self.nodes.iter().any(|n| n.status.is_running())
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut SubAgentNode> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    /// A `Task` / `Agent` call: opens the node (or fills in what the first sight did not know).
    /// `true` when something changed.
    pub fn task_call(
        &mut self,
        id: &str,
        input: &Value,
        parent: Option<&str>,
        now_ms: i64,
    ) -> bool {
        let prompt = truncate_chars(
            &redact_text(str_of(input, "prompt").unwrap_or_default()),
            MAX_PROMPT_CHARS,
        );
        if let Some(n) = self.get_mut(id) {
            // the plain ToolCall and the SubAgent one both announce a nested Task: the second only
            // adds the parent
            let mut changed = false;
            if n.parent.is_none() && parent.is_some() {
                n.parent = parent.map(str::to_string);
                changed = true;
            }
            if n.prompt.is_empty() && !prompt.is_empty() {
                n.prompt = prompt;
                changed = true;
            }
            return changed;
        }
        let title = str_of(input, "description")
            .or_else(|| str_of(input, "prompt"))
            .map(|t| short_args(t, MAX_ARGS_CHARS))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "Subagente".into());
        self.insert(SubAgentNode {
            id: id.to_string(),
            parent: parent.map(str::to_string),
            title,
            subagent_type: str_of(input, "subagent_type").map(str::to_string),
            model: str_of(input, "model").map(str::to_string),
            prompt,
            status: SubStatus::Running,
            started_ms: now_ms,
            finished_ms: None,
            tokens: 0,
            reported_tokens: None,
            tool_uses: 0,
            timeline: VecDeque::new(),
            dropped: 0,
            text: String::new(),
            result: None,
            writing: false,
        });
        true
    }

    fn insert(&mut self, node: SubAgentNode) {
        if self.nodes.len() >= MAX_SUBAGENTS {
            // the oldest finished one; when all run, the oldest
            let at = self
                .nodes
                .iter()
                .position(|n| !n.status.is_running())
                .unwrap_or(0);
            let gone = self.nodes.remove(at);
            // its children lose their parent: they surface at the top instead of dangling
            for n in &mut self.nodes {
                if n.parent.as_deref() == Some(gone.id.as_str()) {
                    n.parent = None;
                }
            }
        }
        self.nodes.push(node);
    }

    /// The result of a `Task` call (the plain `ToolResult`). `true` when it closed a sub-agent.
    pub fn task_result(&mut self, id: &str, ok: bool, summary: &str, now_ms: i64) -> bool {
        let Some(n) = self.get_mut(id) else {
            return false;
        };
        if !n.status.is_running() {
            return false;
        }
        n.status = if ok { SubStatus::Done } else { SubStatus::Error };
        n.finished_ms = Some(now_ms);
        n.writing = false;
        n.result = Some(truncate_chars(&redact_text(summary), MAX_RESULT_CHARS));
        // a sub-agent that ended cannot have tools still running
        for t in n.timeline.iter_mut().filter(|t| t.ok.is_none()) {
            t.ok = Some(ok);
            t.finished_ms = Some(now_ms);
        }
        true
    }

    /// The turn ended (or the process died) with sub-agents still open: they were interrupted.
    pub fn close_running(&mut self, now_ms: i64) -> bool {
        let mut any = false;
        for n in self.nodes.iter_mut().filter(|n| n.status.is_running()) {
            n.status = SubStatus::Error;
            n.finished_ms = Some(now_ms);
            n.writing = false;
            n.result
                .get_or_insert_with(|| "Interrumpido antes de terminar.".into());
            for t in n.timeline.iter_mut().filter(|t| t.ok.is_none()) {
                t.ok = Some(false);
                t.finished_ms = Some(now_ms);
            }
            any = true;
        }
        any
    }

    /// One [`SubAgentEvent`] of the sub-agent `parent_id`. `true` when something changed.
    pub fn apply(&mut self, parent_id: &str, ev: SubAgentEvent, now_ms: i64) -> bool {
        // a sub-agent we never saw start (the app attached late): keep its work anyway
        if self.get(parent_id).is_none() {
            self.task_call(parent_id, &Value::Null, None, now_ms);
        }
        match ev {
            SubAgentEvent::ToolCall {
                id,
                kind,
                name,
                title,
                input_json,
            } => {
                if kind == ToolKind::Task {
                    self.task_call(&id, &input_json, Some(parent_id), now_ms);
                }
                let Some(n) = self.get_mut(parent_id) else {
                    return false;
                };
                n.writing = false;
                n.tool_uses += 1;
                if n.timeline.len() >= MAX_TIMELINE {
                    n.timeline.pop_front();
                    n.dropped += 1;
                }
                n.timeline.push_back(SubTool {
                    id,
                    tool: name,
                    args: short_args(&title, MAX_ARGS_CHARS),
                    started_ms: now_ms,
                    finished_ms: None,
                    ok: None,
                    result: None,
                });
                true
            }
            SubAgentEvent::ToolResult { id, ok, summary } => {
                let Some(n) = self.get_mut(parent_id) else {
                    return false;
                };
                let Some(t) = n.timeline.iter_mut().rev().find(|t| t.id == id) else {
                    return false;
                };
                t.ok = Some(ok);
                t.finished_ms = Some(now_ms);
                let r = short_args(&summary, MAX_TOOL_RESULT_CHARS);
                t.result = (!r.is_empty()).then_some(r);
                true
            }
            SubAgentEvent::Text { text } => {
                let Some(n) = self.get_mut(parent_id) else {
                    return false;
                };
                if !n.text.is_empty() {
                    n.text.push_str("\n\n");
                }
                n.text.push_str(&redact_text(&text));
                let len = n.text.chars().count();
                if len > MAX_TEXT_CHARS {
                    n.text = n.text.chars().skip(len - MAX_TEXT_CHARS).collect();
                }
                n.writing = true;
                true
            }
            SubAgentEvent::Usage {
                model,
                input,
                output,
                cache_create,
                cache_read,
            } => {
                let Some(n) = self.get_mut(parent_id) else {
                    return false;
                };
                n.tokens += input + output + cache_create + cache_read;
                if let Some(m) = model.filter(|m| !m.is_empty()) {
                    n.model = Some(m); // the real model beats the alias the call asked for
                }
                true
            }
            SubAgentEvent::Totals {
                tokens,
                duration_ms,
                tool_uses,
                result,
            } => {
                let Some(n) = self.get_mut(parent_id) else {
                    return false;
                };
                if tokens.is_some() {
                    n.reported_tokens = tokens;
                }
                if let Some(c) = tool_uses {
                    n.tool_uses = n.tool_uses.max(c);
                }
                if let (Some(d), Some(_)) = (duration_ms, n.finished_ms) {
                    n.finished_ms = Some(n.started_ms + d as i64);
                }
                if let Some(r) = result {
                    n.result = Some(truncate_chars(&redact_text(&r), MAX_RESULT_CHARS));
                }
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agents_driver::claude::ClaudeParser;
    use agents_driver::{AgentEvent, AgentKind, AgentStatus};
    use agents_svc::PricingTable;
    use serde_json::json;

    use super::*;
    use crate::model::ThreadId;
    use crate::state::{CostPolicy, ThreadState};

    const FIXTURE: &str =
        include_str!("../../../agents_driver/tests/fixtures/claude_subagent_synthetic.jsonl");

    fn state() -> ThreadState {
        ThreadState::new(
            ThreadId(1),
            AgentKind::ClaudeCode,
            None,
            Arc::new(PricingTable::embedded()),
            CostPolicy::default(),
        )
    }

    fn tool(id: &str, name: &str, title: &str) -> SubAgentEvent {
        SubAgentEvent::ToolCall {
            id: id.into(),
            kind: agents_driver::claude::tool_kind(name),
            name: name.into(),
            title: title.into(),
            input_json: json!({}),
        }
    }

    /// Runs the first `n` lines of the fixture through the real parser and the thread state.
    fn run(n: usize) -> ThreadState {
        let mut st = state();
        let mut p = ClaudeParser::default();
        for (i, line) in FIXTURE.lines().take(n).enumerate() {
            for ev in p.parse_line(line) {
                st.apply(ev, 1000 + i as i64 * 100);
            }
        }
        st
    }

    #[test]
    fn stream_json_becomes_a_nested_tree_with_activity() {
        // up to the nested Agent call's Bash
        let st = run(6);
        let subs = &st.subagents;
        assert_eq!(subs.nodes().len(), 2);
        let t1 = subs.get("toolu_task1").unwrap();
        assert_eq!(t1.title, "Revisar el parser");
        assert_eq!(t1.subagent_type.as_deref(), Some("Explore"));
        assert_eq!(t1.model.as_deref(), Some("claude-sonnet-4")); // the real model wins
        assert_eq!(t1.prompt, "Lee src/parser.rs y dime que falla");
        assert!(t1.status.is_running());
        assert_eq!(t1.parent, None);
        // Read, Grep and the nested Agent call
        assert_eq!(t1.timeline.len(), 3);
        assert_eq!(t1.timeline[0].ok, Some(true));
        assert_eq!(t1.timeline[0].result.as_deref(), Some("fn main() {}"));
        // tokens: s1 counted once (115) + s2 (2)
        assert_eq!(t1.tokens, 117);
        assert_eq!(t1.text, "Voy a leer el archivo.");
        // the nested one hangs from the first and shows its Bash
        let t2 = subs.get("toolu_task2").unwrap();
        assert_eq!(t2.parent.as_deref(), Some("toolu_task1"));
        assert_eq!(t2.subagent_type.as_deref(), Some("general-purpose"));
        assert_eq!(t2.activity().as_deref(), Some("Ejecutando cargo test"));
        assert_eq!(subs.children_of(Some("toolu_task1")).count(), 1);
        assert_eq!(subs.children_of(None).count(), 1);
        // the Grep and the Agent call both run: the latest running tool wins
        assert!(t1.activity().unwrap().starts_with("Delegando"));
    }

    #[test]
    fn results_close_the_nodes_with_totals_and_final_text() {
        let st = run(FIXTURE.lines().count());
        let t2 = st.subagents.get("toolu_task2").unwrap();
        assert_eq!(t2.status, SubStatus::Done);
        assert_eq!(t2.reported_tokens, Some(900));
        assert_eq!(t2.result.as_deref(), Some("Los tests pasan."));
        let t1 = st.subagents.get("toolu_task1").unwrap();
        assert_eq!(t1.status, SubStatus::Done);
        assert_eq!(t1.total_tokens(), 5200);
        assert_eq!(t1.tool_uses, 3);
        assert_eq!(t1.result.as_deref(), Some("El parser falla en la linea 12."));
        assert_eq!(t1.finished_ms, Some(t1.started_ms + 12000));
        assert_eq!(t1.elapsed_ms(99_999_999), 12000);
        assert_eq!(t1.activity(), None);
        assert!(!st.subagents.any_running());
        // the transcript still has its Task row
        assert!(st
            .messages
            .iter()
            .flat_map(|m| m.tool_runs())
            .any(|r| r.id == "toolu_task1"));
    }

    #[test]
    fn activity_lines() {
        assert_eq!(activity_line("Read", "src/foo.rs"), "Leyendo src/foo.rs");
        assert_eq!(activity_line("Bash", "cargo test"), "Ejecutando cargo test");
        assert_eq!(activity_line("Edit", "a.rs"), "Editando a.rs");
        assert_eq!(activity_line("Write", ""), "Escribiendo…");
        assert_eq!(activity_line("Grep", "fn main"), "Buscando fn main");
        assert_eq!(activity_line("mcp__x__y", "z"), "Usando mcp__x__y");
        let mut s = SubAgents::default();
        s.task_call("a", &json!({"description": "x"}), None, 0);
        assert_eq!(s.get("a").unwrap().activity().as_deref(), Some("Pensando…"));
        s.apply("a", SubAgentEvent::Text { text: "hola".into() }, 1);
        assert_eq!(s.get("a").unwrap().activity().as_deref(), Some("Escribiendo…"));
        s.apply("a", tool("r", "Read", "src/foo.rs"), 2);
        assert_eq!(
            s.get("a").unwrap().activity().as_deref(),
            Some("Leyendo src/foo.rs")
        );
        let done = SubAgentEvent::ToolResult {
            id: "r".into(),
            ok: true,
            summary: "ok".into(),
        };
        s.apply("a", done, 3);
        assert_eq!(s.get("a").unwrap().activity().as_deref(), Some("Pensando…"));
    }

    #[test]
    fn timeline_text_and_result_are_capped() {
        let mut s = SubAgents::default();
        let input = json!({"description": "x", "prompt": "p".repeat(10_000)});
        s.task_call("a", &input, None, 0);
        assert_eq!(s.get("a").unwrap().prompt.chars().count(), MAX_PROMPT_CHARS + 1);
        for i in 0..(MAX_TIMELINE + 25) {
            let id = format!("t{i}");
            s.apply("a", tool(&id, "Bash", &"x".repeat(500)), i as i64);
            let res = SubAgentEvent::ToolResult {
                id,
                ok: true,
                summary: "y".repeat(5000),
            };
            s.apply("a", res, i as i64);
        }
        let n = s.get("a").unwrap();
        assert_eq!(n.timeline.len(), MAX_TIMELINE);
        assert_eq!(n.dropped, 25);
        assert_eq!(n.timeline.front().unwrap().id, "t25");
        assert_eq!(n.tool_uses as usize, MAX_TIMELINE + 25);
        assert!(n.timeline.iter().all(|t| t.args.chars().count() <= MAX_ARGS_CHARS + 1));
        assert!(n
            .timeline
            .iter()
            .all(|t| t.result.as_ref().unwrap().chars().count() <= MAX_TOOL_RESULT_CHARS + 1));
        for _ in 0..10 {
            let t = SubAgentEvent::Text {
                text: "z".repeat(1000),
            };
            s.apply("a", t, 0);
        }
        assert!(s.get("a").unwrap().text.chars().count() <= MAX_TEXT_CHARS);
        s.task_result("a", true, &"r".repeat(20_000), 5);
        let r = s.get("a").unwrap().result.clone().unwrap();
        assert!(r.chars().count() <= MAX_RESULT_CHARS + 1);
    }

    #[test]
    fn long_paths_keep_their_tail_and_secrets_are_redacted() {
        let long = format!("C:/{}/foo.rs", "dir/".repeat(60));
        let mut s = SubAgents::default();
        s.apply("a", tool("r", "Read", &long), 0);
        let args = &s.get("a").unwrap().timeline[0].args;
        assert!(args.starts_with('…') && args.ends_with("/foo.rs"));
        assert!(args.chars().count() <= MAX_ARGS_CHARS);
        let cmd = "curl -H \"Authorization: Bearer sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789\"";
        s.apply("a", tool("b", "Bash", cmd), 1);
        assert!(!s.get("a").unwrap().timeline[1]
            .args
            .contains("abcdefghijklmnopqrstuvwxyz"));
    }

    #[test]
    fn the_node_count_is_bounded_and_orphans_surface() {
        let mut s = SubAgents::default();
        s.task_call("p", &json!({"description": "padre"}), None, 0);
        s.task_result("p", true, "ok", 1);
        s.task_call("c", &json!({"description": "hijo"}), Some("p"), 2);
        for i in 0..MAX_SUBAGENTS - 1 {
            s.task_call(&format!("n{i}"), &json!({"description": "n"}), None, 3);
        }
        assert_eq!(s.nodes().len(), MAX_SUBAGENTS);
        assert!(s.get("p").is_none()); // the oldest finished one went
        assert_eq!(s.get("c").map(|n| n.parent.clone()), Some(None));
    }

    #[test]
    fn an_unseen_parent_is_created_and_the_turn_end_interrupts_running_ones() {
        let mut st = state();
        st.apply(
            AgentEvent::SubAgent {
                parent_id: "ghost".into(),
                event: tool("r", "Read", "a.rs"),
            },
            10,
        );
        let g = st.subagents.get("ghost").unwrap();
        assert_eq!(g.title, "Subagente");
        assert!(g.status.is_running());
        let fx = st.apply(AgentEvent::Status(AgentStatus::Done), 50);
        assert!(fx.changed.subagents);
        let g = st.subagents.get("ghost").unwrap();
        assert_eq!(g.status, SubStatus::Error);
        assert_eq!(g.finished_ms, Some(50));
        assert_eq!(g.timeline[0].ok, Some(false));
    }

    #[test]
    fn events_flag_the_change() {
        let mut st = state();
        let fx = st.apply(
            AgentEvent::ToolCall {
                id: "t".into(),
                kind: agents_driver::ToolKind::Task,
                title: "x".into(),
                input_json: json!({"description": "x"}),
            },
            1,
        );
        assert!(fx.changed.subagents && fx.changed.messages);
        let fx = st.apply(
            AgentEvent::ToolCall {
                id: "u".into(),
                kind: agents_driver::ToolKind::Read,
                title: "a".into(),
                input_json: json!({}),
            },
            2,
        );
        assert!(!fx.changed.subagents);
    }
}
