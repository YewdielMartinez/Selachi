use agents_driver::ToolKind;
use serde_json::{json, Value};

use crate::model::{CostSource, Role};

use super::types::{
    ApprovalRow, Block, ExploreGroup, Message, MessageContent, MessageCost, MessageWrite,
    ThinkingBlock, ToolClass, ToolRun, ToolRunWrite, ToolStatus, MAX_TOOL_INPUT_BYTES,
};

/// Build the (redacted) persistence record of a message.
pub fn message_write(m: &Message) -> MessageWrite {
    let blocks: Vec<Block> = m.blocks.iter().map(redacted_block).collect();
    let mut tool_runs = Vec::new();
    for b in &blocks {
        let runs: Vec<&ToolRun> = match b {
            Block::Explored(g) => g.runs.iter().collect(),
            Block::Command(r) | Block::Tool(r) => vec![r],
            _ => continue,
        };
        for r in runs {
            tool_runs.push(ToolRunWrite {
                tool_id: r.id.clone(),
                kind: tool_kind_str(&r.kind),
                title: r.title.clone(),
                input_json: r.input.to_string(),
                result_summary: r.summary.clone(),
                ok: match r.status {
                    ToolStatus::Ok => Some(true),
                    ToolStatus::Failed => Some(false),
                    ToolStatus::Running | ToolStatus::Cancelled => None,
                },
                started_ms: r.started_ms,
                finished_ms: r.finished_ms,
            });
        }
    }
    let content = MessageContent {
        blocks,
        attachments: m.attachments.clone(),
        checkpoint: m.checkpoint.clone(),
    };
    MessageWrite {
        seq: m.seq,
        role: m.role,
        created_ms: m.created_ms,
        content_json: serde_json::to_string(&content).unwrap_or_else(|_| "{\"blocks\":[]}".into()),
        usage_json: m.usage.and_then(|u| serde_json::to_string(&u).ok()),
        cost: m.cost,
        tool_runs,
    }
}

pub(crate) fn tool_kind_str(k: &ToolKind) -> String {
    match k {
        ToolKind::Read => "read".into(),
        ToolKind::Search => "search".into(),
        ToolKind::Edit => "edit".into(),
        ToolKind::Write => "write".into(),
        ToolKind::Command => "command".into(),
        ToolKind::Web => "web".into(),
        ToolKind::Task => "task".into(),
        ToolKind::Other(n) => format!("other:{n}"),
    }
}

// ---------------------------------------------------------------------------
// Redaction / truncation helpers
// ---------------------------------------------------------------------------

pub(crate) fn redact_text(s: &str) -> String {
    store::redact(s).text
}

fn redact_value(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(redact_text(s)),
        Value::Array(a) => Value::Array(a.iter().map(redact_value).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), redact_value(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn redacted_run(r: &ToolRun) -> ToolRun {
    ToolRun {
        title: redact_text(&r.title),
        input: redact_value(&r.input),
        summary: r.summary.as_deref().map(redact_text),
        ..r.clone()
    }
}

pub(crate) fn redacted_block(b: &Block) -> Block {
    match b {
        Block::Text { text } => Block::Text {
            text: redact_text(text),
        },
        Block::Thinking(t) => Block::Thinking(ThinkingBlock {
            text: redact_text(&t.text),
            collapsed: t.collapsed,
        }),
        Block::Explored(g) => Block::Explored(ExploreGroup {
            runs: g.runs.iter().map(redacted_run).collect(),
        }),
        Block::Command(r) => Block::Command(redacted_run(r)),
        Block::Tool(r) => Block::Tool(redacted_run(r)),
        Block::Approval(a) => Block::Approval(ApprovalRow {
            detail: redact_text(&a.detail),
            ..a.clone()
        }),
    }
}

pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

fn shrink(v: &Value, cap: usize) -> Value {
    match v {
        Value::String(s) if s.chars().count() > cap => Value::String(truncate_chars(s, cap)),
        Value::Array(a) => Value::Array(a.iter().map(|x| shrink(x, cap)).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, x)| (k.clone(), shrink(x, cap))).collect())
        }
        other => other.clone(),
    }
}

/// Cap a tool input at [`MAX_TOOL_INPUT_BYTES`] serialized: long string leaves are shortened
/// first (keeping the structure, e.g. `file_path` intact); if that is not enough the value is
/// replaced by `{"_truncated":true,"preview":...}`.
pub fn truncate_input(v: &Value) -> Value {
    if v.to_string().len() <= MAX_TOOL_INPUT_BYTES {
        return v.clone();
    }
    for cap in [1024, 512, 256, 128] {
        let s = shrink(v, cap);
        if s.to_string().len() <= MAX_TOOL_INPUT_BYTES {
            return s;
        }
    }
    let raw = v.to_string();
    let mut end = (MAX_TOOL_INPUT_BYTES - 128).min(raw.len());
    loop {
        while end > 0 && !raw.is_char_boundary(end) {
            end -= 1;
        }
        // JSON escaping (quotes) can grow the preview: shrink until the whole value fits.
        let out = json!({ "_truncated": true, "bytes": raw.len(), "preview": &raw[..end] });
        if end == 0 || out.to_string().len() <= MAX_TOOL_INPUT_BYTES {
            return out;
        }
        end = end * 3 / 4;
    }
}

/// Title from the first user message: first non-empty line, 60 chars.
pub(crate) fn auto_title(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    truncate_chars(line, 60)
}

// ---------------------------------------------------------------------------
// Decoding stored rows
// ---------------------------------------------------------------------------

/// Rebuild a [`Message`] from a stored row. Unparseable content degrades to a text block.
pub(crate) fn message_from_row(
    seq: u32,
    role: Role,
    created_ms: i64,
    content_json: &str,
    usage_json: Option<&str>,
    cost_usd: Option<f64>,
    cost_source: Option<&str>,
) -> Message {
    let content: MessageContent =
        serde_json::from_str(content_json).unwrap_or_else(|_| MessageContent {
            blocks: vec![Block::Text {
                text: content_json.to_string(),
            }],
            ..Default::default()
        });
    Message {
        seq,
        role,
        created_ms,
        blocks: content.blocks,
        usage: usage_json.and_then(|j| serde_json::from_str(j).ok()),
        cost: cost_usd.map(|usd| MessageCost {
            usd,
            source: cost_source
                .and_then(CostSource::parse)
                .unwrap_or(CostSource::Estimated),
        }),
        attachments: content.attachments,
        checkpoint: content.checkpoint,
        streaming: false,
    }
}

/// Paths an edit/write tool call touched, from its input (`file_path`, `path`, Codex
/// `changes[].path`...).
pub fn touched_paths(run: &ToolRun) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>, depth: usize) {
        if depth > 3 {
            return;
        }
        match v {
            Value::Object(o) => {
                for key in ["file_path", "filePath", "path", "notebook_path", "filename"] {
                    if let Some(Value::String(s)) = o.get(key) {
                        if !s.is_empty() {
                            out.push(s.clone());
                        }
                    }
                }
                for key in ["changes", "edits", "files"] {
                    if let Some(x) = o.get(key) {
                        walk(x, out, depth + 1);
                    }
                }
            }
            Value::Array(a) => {
                for x in a {
                    walk(x, out, depth + 1);
                }
            }
            _ => {}
        }
    }
    if !matches!(run.class, ToolClass::Edit) {
        return Vec::new();
    }
    let mut out = Vec::new();
    walk(&run.input, &mut out, 0);
    if out.is_empty() && !run.title.is_empty() && run.title != "file changes" {
        // Codex titles a file change with its comma-joined paths.
        out.extend(run.title.split(", ").map(str::to_string));
    }
    out
}
