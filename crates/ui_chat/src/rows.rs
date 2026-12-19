//! View-model of a conversation: `ThreadState` messages and blocks mapped to flat, owned rows
//! (one list item each), with per-row fingerprints so only rows that really changed are
//! re-measured by the list while the agent streams. Pure: no gpui.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use agents_driver::ToolKind;
use chat_core::state::touched_paths;
use chat_core::turn_summary::{self, TurnSummary, diff_counts};
use chat_core::{
    ApprovalState, Block, Message, MessageCost, Role, ThreadState, ThreadStatus, ToolClass,
    ToolRun, ToolStatus,
};
use serde_json::Value;

use crate::artifacts::{ArtifactIndex, ArtifactSpec, TodoItem};
use crate::dronte_table::DronteTable;
use crate::limit_card::LimitCard;
use crate::md::MdBody;

/// Identity of a row, stable while the conversation grows (used for expand state and diffing).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RowKey {
    User(u32),
    Checkpoint(u32),
    /// `(message seq, block index)`.
    Block(u32, u16),
    Footer(u32),
    System(u32),
    Working,
    Error,
    /// The card of a usage limit (replaces the error row of the turn that hit it).
    Limit,
    /// The images an assistant message produced or mentioned (screenshots in a temp folder).
    Shots(u32),
    /// The local summary of the last finished turn (end of the conversation).
    Summary,
}

impl RowKey {
    /// The message (`seq`) this row belongs to, when it belongs to one.
    pub fn seq(&self) -> Option<u32> {
        match self {
            RowKey::User(seq)
            | RowKey::Checkpoint(seq)
            | RowKey::Footer(seq)
            | RowKey::System(seq)
            | RowKey::Shots(seq)
            | RowKey::Block(seq, _) => Some(*seq),
            RowKey::Working | RowKey::Error | RowKey::Limit | RowKey::Summary => None,
        }
    }
}

/// One line of an "Explored" group.
#[derive(Clone, Debug, PartialEq)]
pub struct ExploreItem {
    pub class: ToolClass,
    pub label: String,
    pub running: bool,
}

#[derive(Clone, Debug)]
pub enum RowKind {
    User {
        text: String,
        attachments: Vec<PathBuf>,
        /// Parsed Dronte result attachments of this message (mini tables, M4).
        dronte_tables: Vec<Rc<DronteTable>>,
        /// Checkpoint taken before the turn ("Restaurar hasta aquí" needs it).
        checkpoint: Option<chat_core::CheckpointRef>,
    },
    Checkpoint {
        id: String,
        label: String,
    },
    Text {
        body: MdBody,
        streaming: bool,
    },
    Thinking {
        text: String,
        streaming: bool,
    },
    Explored {
        label: String,
        items: Vec<ExploreItem>,
        running: bool,
    },
    Command {
        cmd: String,
        status: ToolStatus,
        duration_ms: Option<i64>,
        output: Option<String>,
    },
    Edit {
        verb: &'static str,
        path: Option<String>,
        title: String,
        adds: Option<usize>,
        dels: Option<usize>,
        status: ToolStatus,
        summary: Option<String>,
    },
    Tool {
        title: String,
        class: ToolClass,
        status: ToolStatus,
        duration_ms: Option<i64>,
        summary: Option<String>,
        /// The MCP server and tool when the call went to an MCP server (shown as a chip).
        mcp: Option<(String, String)>,
    },
    /// A skill the agent invoked (Claude Code's `Skill` tool): shown as a chip, not raw JSON.
    Skill {
        name: String,
    },
    Approval {
        request_id: String,
        tool: String,
        detail: String,
        state: ApprovalState,
    },
    System {
        text: String,
    },
    Footer {
        cost: Option<MessageCost>,
        tokens: u64,
    },
    Working,
    Error {
        text: String,
    },
    /// A usage limit ended the turn: the card with the agents that can take over.
    Limit {
        card: LimitCard,
    },
    /// Local images the turn's tools wrote or read, or its text named by absolute path: an
    /// agent's screenshot in `%TEMP%` is otherwise a path nobody can open from the chat.
    Images {
        paths: Vec<PathBuf>,
    },
    /// The plan the agent proposed (`ExitPlanMode`), rendered as Markdown instead of raw JSON.
    Plan {
        body: MdBody,
        version: u32,
        /// The `ExitPlanMode` approval that goes with this plan (id and state), when the agent
        /// asked for one: it drives the "Aceptar y construir" footer and the status label.
        approval: Option<(String, ApprovalState)>,
    },
    /// The agent's task list (`TodoWrite`) with status icons and progress.
    Todos {
        items: Vec<TodoItem>,
        latest: bool,
    },
    /// What the last finished turn did, computed locally.
    TurnSummary {
        summary: TurnSummary,
    },
}

impl RowKind {
    /// Whether clicking the row expands something.
    pub fn is_expandable(&self) -> bool {
        match self {
            RowKind::Thinking { text, .. } => !text.trim().is_empty(),
            RowKind::Explored { items, .. } => !items.is_empty(),
            RowKind::Command { .. } => true,
            RowKind::Tool { summary, .. } => summary.as_ref().is_some_and(|s| !s.trim().is_empty()),
            RowKind::Edit { summary, .. } => summary.as_ref().is_some_and(|s| !s.trim().is_empty()),
            RowKind::Plan { body, .. } => !body.text().trim().is_empty(),
            // The summary toggles from its own header; keeping it out of `is_expandable` stops
            // "expand all" (demos/memory benches) from unfolding it over the whole viewport.
            RowKind::TurnSummary { .. } => false,
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChatRow {
    pub key: RowKey,
    /// Fingerprint of everything the row displays.
    pub fp: u64,
    pub kind: RowKind,
}

impl ChatRow {
    fn new(key: RowKey, fp: u64, kind: RowKind) -> Rc<Self> {
        Rc::new(Self { key, fp, kind })
    }
}

// ---------------------------------------------------------------------------------------------
// Tool input helpers
// ---------------------------------------------------------------------------------------------

fn str_of<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
}

/// The command line of a command run: `input.command` (string or argv array), else its title.
pub fn command_text(run: &ToolRun) -> String {
    if let Some(s) = str_of(&run.input, &["command", "cmd"]) {
        return s.to_string();
    }
    for k in ["command", "cmd"] {
        if let Some(Value::Array(a)) = run.input.get(k) {
            let parts: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
            if !parts.is_empty() {
                return parts.join(" ");
            }
        }
    }
    run.title.clone()
}

/// The skill a Claude Code `Skill` tool call invokes (`{"skill": "pdf"}`), if this is one.
fn skill_name(run: &ToolRun) -> Option<String> {
    match &run.kind {
        ToolKind::Other(name) if name.eq_ignore_ascii_case("skill") => {
            str_of(&run.input, &["skill", "name"]).map(str::to_string)
        }
        _ => None,
    }
}

fn explore_item(run: &ToolRun) -> ExploreItem {
    let verb = match run.class {
        ToolClass::List => "Listed",
        ToolClass::Search => "Searched",
        _ => "Read",
    };
    let subject = if run.title.trim().is_empty() {
        str_of(
            &run.input,
            &["path", "file_path", "pattern", "query", "directory"],
        )
        .unwrap_or("")
        .to_string()
    } else {
        run.title.clone()
    };
    ExploreItem {
        class: run.class,
        label: format!("{verb} {subject}").trim().to_string(),
        running: run.is_running(),
    }
}

// ---------------------------------------------------------------------------------------------
// Fingerprints
// ---------------------------------------------------------------------------------------------

fn hash_text(h: &mut DefaultHasher, text: &str) {
    text.len().hash(h);
    let b = text.as_bytes();
    b[b.len().saturating_sub(64)..].hash(h);
}

fn hash_run(h: &mut DefaultHasher, r: &ToolRun) {
    r.id.hash(h);
    r.status.hash(h);
    r.finished_ms.hash(h);
    r.title.len().hash(h);
    r.summary.as_ref().map(String::len).hash(h);
}

fn block_fp(b: &Block, streaming_tail: bool) -> u64 {
    let mut h = DefaultHasher::new();
    streaming_tail.hash(&mut h);
    match b {
        Block::Text { text } => {
            0u8.hash(&mut h);
            hash_text(&mut h, text);
        }
        Block::Thinking(t) => {
            1u8.hash(&mut h);
            hash_text(&mut h, &t.text);
        }
        Block::Explored(g) => {
            2u8.hash(&mut h);
            g.runs.len().hash(&mut h);
            for r in &g.runs {
                hash_run(&mut h, r);
            }
        }
        Block::Command(r) => {
            3u8.hash(&mut h);
            hash_run(&mut h, r);
        }
        Block::Tool(r) => {
            4u8.hash(&mut h);
            hash_run(&mut h, r);
        }
        Block::Approval(a) => {
            5u8.hash(&mut h);
            a.request_id.hash(&mut h);
            a.state.hash(&mut h);
        }
    }
    h.finish()
}

fn message_fp(m: &Message) -> u64 {
    let mut h = DefaultHasher::new();
    (m.role as u8).hash(&mut h);
    m.streaming.hash(&mut h);
    m.blocks.len().hash(&mut h);
    m.attachments.len().hash(&mut h);
    m.checkpoint.as_ref().map(|c| c.id.clone()).hash(&mut h);
    m.cost
        .map(|c| (c.usd.to_bits(), c.source as u8))
        .hash(&mut h);
    m.usage.map(|u| u.total()).hash(&mut h);
    for (i, b) in m.blocks.iter().enumerate() {
        block_fp(b, m.streaming && i + 1 == m.blocks.len()).hash(&mut h);
    }
    h.finish()
}

// ---------------------------------------------------------------------------------------------
// Mapping
// ---------------------------------------------------------------------------------------------

fn artifact_row(seq: u32, ix: u16, spec: &ArtifactSpec) -> Rc<ChatRow> {
    let key = RowKey::Block(seq, ix);
    let mut h = DefaultHasher::new();
    let kind = match spec {
        ArtifactSpec::Plan { markdown, version } => {
            markdown.hash(&mut h);
            version.hash(&mut h);
            RowKind::Plan {
                body: MdBody::new(markdown.clone()),
                version: *version,
                approval: None,
            }
        }
        ArtifactSpec::Todos { items, latest } => {
            items.len().hash(&mut h);
            for it in items {
                it.text.hash(&mut h);
                format!("{:?}", it.state).hash(&mut h);
            }
            latest.hash(&mut h);
            RowKind::Todos {
                items: items.clone(),
                latest: *latest,
            }
        }
    };
    ChatRow::new(key, h.finish(), kind)
}

fn run_row(seq: u32, ix: u16, fp: u64, block: &Block, arts: &ArtifactIndex) -> Option<Rc<ChatRow>> {
    let key = RowKey::Block(seq, ix);
    if let Some(spec) = arts.get(seq, ix) {
        return Some(artifact_row(seq, ix, spec));
    }
    match block {
        Block::Command(r) => Some(ChatRow::new(
            key,
            fp,
            RowKind::Command {
                cmd: command_text(r),
                status: r.status,
                duration_ms: r.duration_ms(),
                output: r.summary.clone().filter(|s| !s.trim().is_empty()),
            },
        )),
        Block::Tool(r) if r.class == ToolClass::Edit => {
            let path = touched_paths(r).into_iter().next();
            let (adds, dels) = match diff_counts(r) {
                Some((a, d)) => (Some(a), Some(d)),
                None => (None, None),
            };
            Some(ChatRow::new(
                key,
                fp,
                RowKind::Edit {
                    verb: if r.kind == ToolKind::Write {
                        "Wrote"
                    } else {
                        "Edited"
                    },
                    path,
                    title: r.title.clone(),
                    adds,
                    dels,
                    status: r.status,
                    summary: r.summary.clone().filter(|s| !s.trim().is_empty()),
                },
            ))
        }
        Block::Tool(r) => match skill_name(r) {
            Some(name) => Some(ChatRow::new(key, fp, RowKind::Skill { name })),
            None => Some(ChatRow::new(
                key,
                fp,
                RowKind::Tool {
                    title: r.title.clone(),
                    class: r.class,
                    status: r.status,
                    duration_ms: r.duration_ms(),
                    summary: r.summary.clone().filter(|s| !s.trim().is_empty()),
                    mcp: match &r.kind {
                        ToolKind::Other(name) => crate::slash::mcp_parts(name),
                        _ => None,
                    },
                },
            )),
        },
        _ => None,
    }
}

fn message_rows(m: &Message, arts: &ArtifactIndex) -> Vec<Rc<ChatRow>> {
    let seq = m.seq;
    let mut out = Vec::new();
    match m.role {
        Role::User => {
            if let Some(cp) = &m.checkpoint {
                let mut h = DefaultHasher::new();
                cp.id.hash(&mut h);
                out.push(ChatRow::new(
                    RowKey::Checkpoint(seq),
                    h.finish(),
                    RowKind::Checkpoint {
                        id: cp.id.clone(),
                        label: cp.label.clone(),
                    },
                ));
            }
            let text = m.plain_text();
            let dronte_tables: Vec<Rc<DronteTable>> = m
                .attachments
                .iter()
                .filter_map(|p| DronteTable::from_attachment(p).map(Rc::new))
                .collect();
            let mut h = DefaultHasher::new();
            hash_text(&mut h, &text);
            m.attachments.len().hash(&mut h);
            for table in &dronte_tables {
                table.content_hash().hash(&mut h);
            }
            m.checkpoint.as_ref().map(|c| c.id.clone()).hash(&mut h);
            out.push(ChatRow::new(
                RowKey::User(seq),
                h.finish(),
                RowKind::User {
                    text,
                    attachments: m.attachments.clone(),
                    dronte_tables,
                    checkpoint: m.checkpoint.clone(),
                },
            ));
        }
        Role::System => {
            let text = m.plain_text();
            let mut h = DefaultHasher::new();
            hash_text(&mut h, &text);
            out.push(ChatRow::new(
                RowKey::System(seq),
                h.finish(),
                RowKind::System { text },
            ));
        }
        Role::Assistant => {
            let n = m.blocks.len();
            for (i, b) in m.blocks.iter().enumerate() {
                let ix = i as u16;
                let tail = m.streaming && i + 1 == n;
                let fp = block_fp(b, tail);
                let row = match b {
                    Block::Text { text } if !text.trim().is_empty() => Some(ChatRow::new(
                        RowKey::Block(seq, ix),
                        fp,
                        RowKind::Text {
                            body: MdBody::new(text.clone()),
                            streaming: tail,
                        },
                    )),
                    Block::Text { .. } => None,
                    Block::Thinking(t) => Some(ChatRow::new(
                        RowKey::Block(seq, ix),
                        fp,
                        RowKind::Thinking {
                            text: t.text.clone(),
                            streaming: tail,
                        },
                    )),
                    Block::Explored(g) => Some(ChatRow::new(
                        RowKey::Block(seq, ix),
                        fp,
                        RowKind::Explored {
                            label: g.label(),
                            items: g.runs.iter().map(explore_item).collect(),
                            running: g.is_running(),
                        },
                    )),
                    Block::Command(_) | Block::Tool(_) => run_row(seq, ix, fp, b, arts),
                    Block::Approval(a) => Some(ChatRow::new(
                        RowKey::Block(seq, ix),
                        fp,
                        RowKind::Approval {
                            request_id: a.request_id.clone(),
                            tool: a.tool.clone(),
                            detail: a.detail.clone(),
                            state: a.state,
                        },
                    )),
                };
                out.extend(row);
            }
            let shots = message_images(m);
            if !shots.is_empty() {
                let mut h = DefaultHasher::new();
                shots.hash(&mut h);
                out.push(ChatRow::new(
                    RowKey::Shots(seq),
                    h.finish(),
                    RowKind::Images { paths: shots },
                ));
            }
            if !m.streaming && (m.cost.is_some() || m.usage.is_some()) {
                let tokens = m.usage.map_or(0, |u| u.total());
                let mut h = DefaultHasher::new();
                m.cost
                    .map(|c| (c.usd.to_bits(), c.source as u8))
                    .hash(&mut h);
                tokens.hash(&mut h);
                out.push(ChatRow::new(
                    RowKey::Footer(seq),
                    h.finish(),
                    RowKind::Footer {
                        cost: m.cost,
                        tokens,
                    },
                ));
            }
        }
    }
    out
}

/// An absolute image path in `raw` (`C:\x.png`, `/c/x.png` from Git Bash), when the file exists.
fn existing_image(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim().trim_matches(['"', '\'']);
    let path =
        match raw.as_bytes() {
            // Git Bash spells `C:\x` as `/c/x`.
            [b'/', d, b'/', ..] if cfg!(windows) && d.is_ascii_alphabetic() => PathBuf::from(
                format!("{}:{}", (*d as char).to_ascii_uppercase(), &raw[2..]),
            ),
            _ => PathBuf::from(raw),
        };
    (path.is_absolute() && crate::composer::is_image_path(&path) && path.is_file()).then_some(path)
}

/// Image paths named in `text`: the whole string first (a `file_path` value may hold spaces),
/// then every path-looking word.
fn images_in(text: &str, out: &mut Vec<PathBuf>) {
    let mut push = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    if text.len() < 1024
        && !text.contains('\n')
        && let Some(p) = existing_image(text)
    {
        push(p);
        return;
    }
    for r in crate::tint::find_paths(text) {
        // `![alt](path)` is already shown by the Markdown row.
        if text[..r.range.start].ends_with("](") {
            continue;
        }
        if crate::composer::is_image_path(Path::new(&r.path))
            && let Some(p) = existing_image(&r.path)
        {
            push(p);
        }
    }
}

fn value_images(v: &Value, out: &mut Vec<PathBuf>) {
    match v {
        Value::String(s) => images_in(s, out),
        Value::Array(a) => a.iter().for_each(|v| value_images(v, out)),
        Value::Object(o) => o.values().for_each(|v| value_images(v, out)),
        _ => {}
    }
}

fn run_images(r: &ToolRun, out: &mut Vec<PathBuf>) {
    value_images(&r.input, out);
    images_in(&r.title, out);
    if let Some(s) = &r.summary {
        images_in(s, out);
    }
}

/// Existing local images an assistant message's tools and text point at, in order, once each.
pub fn message_images(m: &Message) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if m.role != Role::Assistant {
        return out;
    }
    for b in &m.blocks {
        match b {
            Block::Text { text } => images_in(text, &mut out),
            Block::Command(r) | Block::Tool(r) => run_images(r, &mut out),
            Block::Explored(g) => g.runs.iter().for_each(|r| run_images(r, &mut out)),
            _ => {}
        }
    }
    out
}

/// Rows already built per message, keyed by `seq` with the message fingerprint they came from.
#[derive(Default)]
pub struct RowCache {
    msgs: HashMap<u32, (u64, Vec<Rc<ChatRow>>)>,
}

/// The whole conversation as rows: one list item each. Unchanged messages come from `cache`.
pub fn build_rows(st: &ThreadState, cache: &mut RowCache) -> Vec<Rc<ChatRow>> {
    let arts = crate::artifacts::collect(&st.messages);
    let mut out = Vec::new();
    for m in &st.messages {
        let fp = message_fp(m);
        // Messages with an artifact are rebuilt every frame: a newer task list collapses the
        // older cards even though those messages themselves did not change.
        let pinned = arts.contains_seq(m.seq);
        match cache.msgs.get(&m.seq) {
            Some((cached, rows)) if *cached == fp && !pinned => out.extend(rows.iter().cloned()),
            _ => {
                let rows = message_rows(m, &arts);
                out.extend(rows.iter().cloned());
                cache.msgs.insert(m.seq, (fp, rows));
            }
        }
    }
    link_plan_approvals(&mut out);
    let count = st.messages.len() as u32;
    cache.msgs.retain(|seq, _| *seq < count);
    match st.status {
        ThreadStatus::Error => {
            if let Some(e) = st.error.as_ref().filter(|e| !e.trim().is_empty()) {
                let mut h = DefaultHasher::new();
                e.hash(&mut h);
                out.push(ChatRow::new(
                    RowKey::Error,
                    h.finish(),
                    RowKind::Error { text: e.clone() },
                ));
            }
        }
        ThreadStatus::Working => out.push(ChatRow::new(RowKey::Working, 0, RowKind::Working)),
        _ => {}
    }
    // End of a finished turn: what it did, computed locally (no model call).
    if st.status == ThreadStatus::Done
        && let Some(summary) = turn_summary::summarize_last_turn(&st.messages, st.plan.as_ref())
    {
        let mut h = DefaultHasher::new();
        summary.hash(&mut h);
        out.push(ChatRow::new(
            RowKey::Summary,
            h.finish(),
            RowKind::TurnSummary { summary },
        ));
    }
    out
}

/// Pairs every plan row with the first `ExitPlanMode` approval after it (before the next plan):
/// the plan card then owns the accept / refine buttons and the approval row stays silent.
fn link_plan_approvals(rows: &mut [Rc<ChatRow>]) {
    for i in 0..rows.len() {
        let RowKind::Plan { body, version, .. } = &rows[i].kind else {
            continue;
        };
        let found = rows[i + 1..]
            .iter()
            .take_while(|r| !matches!(r.kind, RowKind::Plan { .. }))
            .find_map(|r| match &r.kind {
                RowKind::Approval {
                    request_id,
                    tool,
                    state,
                    ..
                } if tool == crate::artifacts::PLAN_TOOL => Some((request_id.clone(), *state)),
                _ => None,
            });
        let Some(found) = found else { continue };
        let mut h = DefaultHasher::new();
        rows[i].fp.hash(&mut h);
        found.0.hash(&mut h);
        found.1.hash(&mut h);
        let kind = RowKind::Plan {
            body: body.clone(),
            version: *version,
            approval: Some(found),
        };
        rows[i] = ChatRow::new(rows[i].key.clone(), h.finish(), kind);
    }
}

/// The row of a usage limit card (its fingerprint is the card itself).
pub(crate) fn limit_row(card: LimitCard) -> Rc<ChatRow> {
    let mut h = DefaultHasher::new();
    card.hash(&mut h);
    ChatRow::new(RowKey::Limit, h.finish(), RowKind::Limit { card })
}

/// What the list has to be told after the rows changed: replace `old` items by `new_len`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Splice {
    pub old: Range<usize>,
    pub new_len: usize,
}

/// Smallest splice turning `old` into `new` (common head and tail are kept), `None` if equal.
/// Rows are compared by key and fingerprint; any `PartialEq` item works (the thread list uses it).
pub fn diff_rows<T: PartialEq>(old: &[T], new: &[T]) -> Option<Splice> {
    if old == new {
        return None;
    }
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    Some(Splice {
        old: head..old.len() - tail,
        new_len: new.len() - head - tail,
    })
}

/// `(key, fp)` pairs of rows, the input of [`diff_rows`].
pub fn keys_of(rows: &[Rc<ChatRow>]) -> Vec<(RowKey, u64)> {
    rows.iter().map(|r| (r.key.clone(), r.fp)).collect()
}

/// Whether a click on the "ask" row buttons still means something.
pub fn approval_is_pending(state: ApprovalState) -> bool {
    state == ApprovalState::Pending
}

/// Spanish word for an answered approval.
pub fn approval_outcome(state: ApprovalState) -> &'static str {
    match state {
        ApprovalState::Pending => "Esperando permiso",
        ApprovalState::Allowed => "Permitido",
        ApprovalState::Denied => "Rechazado",
        ApprovalState::AlwaysAllowed => "Permitido siempre",
        ApprovalState::Expired => "Sin respuesta",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agents_driver::{AgentEvent, AgentKind, AgentStatus, ToolKind};
    use chat_core::{CostPolicy, ThreadId};
    use serde_json::json;
    use std::sync::Arc;

    fn state() -> ThreadState {
        ThreadState::new(
            ThreadId(1),
            AgentKind::ClaudeCode,
            Some("opus".into()),
            Arc::new(agents_svc::PricingTable::embedded()),
            CostPolicy::default(),
        )
    }

    fn call(id: &str, kind: ToolKind, title: &str, input: Value) -> AgentEvent {
        AgentEvent::ToolCall {
            id: id.into(),
            kind,
            title: title.into(),
            input_json: input,
        }
    }

    fn kinds(rows: &[Rc<ChatRow>]) -> Vec<&'static str> {
        rows.iter()
            .map(|r| match r.kind {
                RowKind::User { .. } => "user",
                RowKind::Checkpoint { .. } => "checkpoint",
                RowKind::Text { .. } => "text",
                RowKind::Thinking { .. } => "thinking",
                RowKind::Explored { .. } => "explored",
                RowKind::Command { .. } => "command",
                RowKind::Edit { .. } => "edit",
                RowKind::Tool { .. } => "tool",
                RowKind::Skill { .. } => "skill",
                RowKind::Approval { .. } => "approval",
                RowKind::System { .. } => "system",
                RowKind::Footer { .. } => "footer",
                RowKind::Working => "working",
                RowKind::Error { .. } => "error",
                RowKind::Limit { .. } => "limit",
                RowKind::Images { .. } => "images",
                RowKind::Plan { .. } => "plan",
                RowKind::Todos { .. } => "todos",
                RowKind::TurnSummary { .. } => "summary",
            })
            .collect()
    }

    #[test]
    fn maps_a_whole_turn_to_rows() {
        let mut s = state();
        s.begin_user_message("arregla el parser", vec![], None, 1);
        s.apply(
            AgentEvent::Thinking {
                text: "hmm".into(),
                delta: false,
            },
            2,
        );
        s.apply(call("a", ToolKind::Other("LS".into()), "src", json!({})), 3);
        s.apply(call("b", ToolKind::Search, "fn parse", json!({})), 4);
        s.apply(
            AgentEvent::Text {
                text: "Voy a editar.".into(),
                delta: false,
            },
            5,
        );
        s.apply(
            call(
                "c",
                ToolKind::Command,
                "cargo test",
                json!({"command": "cargo test -p parser"}),
            ),
            6,
        );
        s.apply(
            AgentEvent::ToolResult {
                id: "c".into(),
                ok: true,
                summary: "ok".into(),
            },
            3006,
        );
        s.apply(
            call("d", ToolKind::Edit, "src/lib.rs", json!({"file_path": "src/lib.rs", "old_string": "a\nb\nc", "new_string": "a\nB\nC\nD"})),
            3007,
        );
        s.apply(
            AgentEvent::ApprovalRequest {
                id: "r1".into(),
                tool: "Bash".into(),
                detail: "rm x".into(),
            },
            3008,
        );
        let rows = build_rows(&s, &mut RowCache::default());
        assert_eq!(
            kinds(&rows),
            vec![
                "user", "thinking", "explored", "text", "command", "edit", "approval", "working"
            ]
        );
        let RowKind::Explored { label, items, .. } = &rows[2].kind else {
            panic!()
        };
        assert_eq!(label, "Explored · 1 list · 1 search");
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].label, "Searched fn parse");
        let RowKind::Command {
            cmd,
            status,
            duration_ms,
            ..
        } = &rows[4].kind
        else {
            panic!()
        };
        assert_eq!(cmd, "cargo test -p parser");
        assert_eq!(*status, ToolStatus::Ok);
        assert_eq!(*duration_ms, Some(3000));
        let RowKind::Edit {
            path,
            adds,
            dels,
            verb,
            ..
        } = &rows[5].kind
        else {
            panic!()
        };
        assert_eq!(path.as_deref(), Some("src/lib.rs"));
        assert_eq!((*adds, *dels), (Some(3), Some(2)));
        assert_eq!(*verb, "Edited");
        let RowKind::Approval {
            request_id, state, ..
        } = &rows[6].kind
        else {
            panic!()
        };
        assert_eq!(request_id, "r1");
        assert_eq!(*state, ApprovalState::Pending);
    }

    #[test]
    fn finished_turn_gets_a_footer_with_cost_and_no_working_row() {
        let mut s = state();
        s.begin_user_message("hola", vec![], None, 1);
        s.apply(
            AgentEvent::Text {
                text: "hola!".into(),
                delta: false,
            },
            2,
        );
        s.apply(
            AgentEvent::Usage {
                input: 100,
                output: 50,
                cache_create: 0,
                cache_read: 0,
                cost_usd: Some(0.12),
                context_window: Some(1_000_000),
            },
            3,
        );
        s.apply(AgentEvent::Status(AgentStatus::Done), 4);
        let rows = build_rows(&s, &mut RowCache::default());
        assert_eq!(kinds(&rows), vec!["user", "text", "footer"]);
        let RowKind::Footer { cost, tokens } = &rows[2].kind else {
            panic!()
        };
        assert_eq!(*tokens, 150);
        let c = cost.expect("cost");
        assert!((c.usd - 0.12).abs() < 1e-9);
        assert_eq!(c.source, chat_core::CostSource::Reported);
    }

    #[test]
    fn images_written_or_read_by_tools_get_a_shots_row() {
        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("shot.png");
        image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255]))
            .save(&shot)
            .unwrap();
        let spaced = dir.path().join("a b.png");
        image::RgbaImage::from_pixel(2, 2, image::Rgba([4, 5, 6, 255]))
            .save(&spaced)
            .unwrap();
        let missing = dir.path().join("gone.png");
        let mut s = state();
        s.begin_user_message("mira la captura", vec![], None, 1);
        s.apply(
            call(
                "a",
                ToolKind::Command,
                "captura",
                json!({"command": format!("npx playwright screenshot > {}", shot.display())}),
            ),
            2,
        );
        s.apply(
            call(
                "b",
                ToolKind::Read,
                "leer",
                json!({"file_path": spaced.display().to_string()}),
            ),
            3,
        );
        s.apply(
            AgentEvent::Text {
                text: format!(
                    "listo {}, nada en {} y ![x]({})",
                    shot.display(),
                    missing.display(),
                    spaced.display()
                ),
                delta: false,
            },
            4,
        );
        let assistant = s
            .messages
            .iter()
            .find(|m| m.role == Role::Assistant)
            .expect("assistant message");
        // In order, once each; the missing file and the Markdown image are not added.
        assert_eq!(
            message_images(assistant),
            vec![shot.clone(), spaced.clone()]
        );
        let rows = build_rows(&s, &mut RowCache::default());
        assert_eq!(kinds(&rows).iter().filter(|k| **k == "images").count(), 1);
        let paths = rows
            .iter()
            .find_map(|r| match &r.kind {
                RowKind::Images { paths } => Some(paths),
                _ => None,
            })
            .expect("a shots row");
        assert_eq!(paths, &vec![shot, spaced]);
    }

    #[test]
    fn plan_and_todos_become_artifact_rows_instead_of_tool_json() {
        let mut s = state();
        s.begin_user_message("hazlo", vec![], None, 1);
        s.apply(
            call(
                "p",
                ToolKind::Other("ExitPlanMode".into()),
                "ExitPlanMode",
                json!({"plan": "# Plan\n\n- revisar\n- editar"}),
            ),
            2,
        );
        s.apply(
            call(
                "t",
                ToolKind::Other("TodoWrite".into()),
                "TodoWrite",
                json!({"todos": [
                    {"content": "revisar", "status": "completed"},
                    {"content": "editar", "status": "in_progress"},
                    {"content": "probar", "status": "pending"}
                ]}),
            ),
            3,
        );
        let rows = build_rows(&s, &mut RowCache::default());
        let ks = kinds(&rows);
        assert!(ks.contains(&"plan"), "{ks:?}");
        assert!(ks.contains(&"todos"), "{ks:?}");
        assert!(!ks.contains(&"tool"), "raw tool JSON is not a row: {ks:?}");
        let (items, latest) = rows
            .iter()
            .find_map(|r| match &r.kind {
                RowKind::Todos { items, latest } => Some((items, latest)),
                _ => None,
            })
            .expect("a todos row");
        assert!(latest);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].state, agents_driver::TaskState::Done);
        let (version, markdown) = rows
            .iter()
            .find_map(|r| match &r.kind {
                RowKind::Plan { body, version, .. } => Some((*version, body.text().to_string())),
                _ => None,
            })
            .expect("a plan row");
        assert_eq!(version, 1);
        assert!(markdown.contains("- revisar"));
    }

    #[test]
    fn a_finished_turn_gets_a_local_summary_row() {
        let mut s = state();
        s.begin_user_message("pruébalo", vec![], None, 1);
        s.apply(
            call(
                "c",
                ToolKind::Command,
                "cargo test",
                json!({"command": "cargo test"}),
            ),
            2,
        );
        s.apply(
            AgentEvent::ToolResult {
                id: "c".into(),
                ok: true,
                summary: "test result: ok. 7 passed; 0 failed".into(),
            },
            3,
        );
        s.apply(AgentEvent::Status(AgentStatus::Done), 4);
        let rows = build_rows(&s, &mut RowCache::default());
        let last = rows.last().expect("rows");
        assert_eq!(last.key, RowKey::Summary);
        let RowKind::TurnSummary { summary } = &last.kind else {
            panic!("a summary row: {:?}", last.kind);
        };
        assert_eq!(summary.tests.len(), 1);
        assert_eq!(summary.tests[0].passed, Some(7));
        assert!(summary.tests[0].ok);
    }

    #[test]
    fn a_skill_tool_event_becomes_a_skill_row() {
        let mut s = state();
        s.begin_user_message("revisa esto", vec![], None, 1);
        s.apply(
            call(
                "s",
                ToolKind::Other("Skill".into()),
                "Skill",
                json!({"skill": "pdf", "args": "revisa esto"}),
            ),
            2,
        );
        let rows = build_rows(&s, &mut RowCache::default());
        assert_eq!(kinds(&rows), vec!["user", "skill", "working"]);
        let RowKind::Skill { name } = &rows[1].kind else {
            panic!("a skill row: {:?}", rows[1].kind);
        };
        assert_eq!(name, "pdf");
    }

    #[test]
    fn checkpoint_row_precedes_its_user_message() {
        let mut s = state();
        s.begin_user_message(
            "hazlo",
            vec![PathBuf::from("a.txt")],
            Some(chat_core::CheckpointRef {
                id: "cp1".into(),
                label: "antes del turno 1".into(),
            }),
            1,
        );
        let rows = build_rows(&s, &mut RowCache::default());
        assert_eq!(&kinds(&rows)[..2], &["checkpoint", "user"]);
        let RowKind::Checkpoint { id, label } = &rows[0].kind else {
            panic!()
        };
        assert_eq!((id.as_str(), label.as_str()), ("cp1", "antes del turno 1"));
        let RowKind::User { attachments, .. } = &rows[1].kind else {
            panic!()
        };
        assert_eq!(attachments.len(), 1);
        let RowKind::User { checkpoint, .. } = &rows[1].kind else {
            panic!()
        };
        assert_eq!(checkpoint.as_ref().map(|c| c.id.as_str()), Some("cp1"));
        assert_eq!(rows[1].key.seq(), Some(0));
        assert_eq!(rows[0].key.seq(), Some(0));
        assert_eq!(RowKey::Working.seq(), None);
    }

    #[test]
    fn a_user_row_without_a_checkpoint_says_so() {
        let mut s = state();
        s.begin_user_message("sin checkpoint", vec![], None, 1);
        let rows = build_rows(&s, &mut RowCache::default());
        let RowKind::User { checkpoint, .. } = &rows[0].kind else {
            panic!()
        };
        assert!(checkpoint.is_none(), "rewind must be disabled");
    }

    #[test]
    fn streaming_text_changes_only_the_last_row() {
        let mut s = state();
        let mut cache = RowCache::default();
        s.begin_user_message("hola", vec![], None, 1);
        s.apply(
            AgentEvent::Text {
                text: "Hola".into(),
                delta: true,
            },
            2,
        );
        let a = build_rows(&s, &mut cache);
        s.apply(
            AgentEvent::Text {
                text: " mundo".into(),
                delta: true,
            },
            3,
        );
        let b = build_rows(&s, &mut cache);
        let (ka, kb) = (keys_of(&a), keys_of(&b));
        let sp = diff_rows(&ka, &kb).expect("changed");
        // user row kept; the text row is replaced by one row; the working row stays
        assert_eq!(sp.old.start, 1);
        assert_eq!(sp.new_len, sp.old.len());
        assert!(sp.old.len() <= 1, "{sp:?}");
        let RowKind::Text { streaming, .. } = &b[1].kind else {
            panic!()
        };
        assert!(*streaming);
    }

    #[test]
    fn unchanged_messages_are_reused_from_the_cache() {
        let mut s = state();
        let mut cache = RowCache::default();
        s.begin_user_message("hola", vec![], None, 1);
        s.apply(
            AgentEvent::Text {
                text: "uno".into(),
                delta: false,
            },
            2,
        );
        s.apply(AgentEvent::Status(AgentStatus::Done), 3);
        let a = build_rows(&s, &mut cache);
        let b = build_rows(&s, &mut cache);
        assert!(Rc::ptr_eq(&a[0], &b[0]));
        assert!(Rc::ptr_eq(&a[1], &b[1]));
        assert_eq!(diff_rows(&keys_of(&a), &keys_of(&b)), None);
    }

    #[test]
    fn diff_rows_keeps_head_and_tail() {
        let k = |i: u32, fp: u64| (RowKey::User(i), fp);
        let old = vec![k(0, 1), k(1, 1), k(2, 1), k(3, 1)];
        let new = vec![k(0, 1), k(1, 9), k(1, 8), k(3, 1)];
        // k(2,1) differs from k(1,8) so the middle is replaced
        let sp = diff_rows(&old, &new).unwrap();
        assert_eq!(
            sp,
            Splice {
                old: 1..3,
                new_len: 2
            }
        );
        assert_eq!(diff_rows(&old, &old), None);
        let grown = vec![k(0, 1), k(1, 1), k(2, 1), k(3, 1), k(4, 1)];
        assert_eq!(
            diff_rows(&old, &grown),
            Some(Splice {
                old: 4..4,
                new_len: 1
            })
        );
        assert_eq!(
            diff_rows(&grown, &old),
            Some(Splice {
                old: 4..5,
                new_len: 0
            })
        );
    }

    #[test]
    fn diff_counts_understand_the_known_tools() {
        let run = |input: Value| ToolRun {
            id: "x".into(),
            kind: ToolKind::Edit,
            class: ToolClass::Edit,
            title: "t".into(),
            input,
            status: ToolStatus::Ok,
            summary: None,
            started_ms: 0,
            finished_ms: Some(1),
        };
        assert_eq!(
            diff_counts(&run(json!({"content": "a\nb\nc\n"}))),
            Some((3, 0))
        );
        assert_eq!(
            diff_counts(&run(json!({"old_string": "x", "new_string": "x"}))),
            Some((0, 0))
        );
        assert_eq!(
            diff_counts(&run(
                json!({"edits": [{"old_string": "a", "new_string": "b"}, {"old_string": "", "new_string": "c\nd"}]})
            )),
            Some((3, 1))
        );
        assert_eq!(
            diff_counts(&run(
                json!({"changes": [{"path": "a", "diff": "--- a\n+++ a\n@@\n-x\n+y\n+z"}]})
            )),
            Some((2, 1))
        );
        assert_eq!(diff_counts(&run(json!({"file_path": "a"}))), None);
    }

    #[test]
    fn error_state_shows_an_error_row() {
        let mut s = state();
        s.begin_user_message("x", vec![], None, 1);
        s.apply(AgentEvent::Status(AgentStatus::Error("sin red".into())), 2);
        let rows = build_rows(&s, &mut RowCache::default());
        assert_eq!(kinds(&rows).last(), Some(&"error"));
    }

    #[test]
    fn expandable_rows() {
        assert!(
            RowKind::Command {
                cmd: "x".into(),
                status: ToolStatus::Ok,
                duration_ms: None,
                output: None
            }
            .is_expandable()
        );
        assert!(!RowKind::Working.is_expandable());
        assert!(
            !RowKind::Thinking {
                text: " ".into(),
                streaming: true
            }
            .is_expandable()
        );
        assert!(
            RowKind::Thinking {
                text: "x".into(),
                streaming: false
            }
            .is_expandable()
        );
    }
}
