//! OpenCode 2.x sessions: the `session_v2`, `session_message` and `session_part` tables.
//!
//! The real database weighs many gigabytes, so every query on messages or parts is bounded to one
//! session and goes through its indexes (`session_message(session_id, seq)`,
//! `session_part(session_id, message_id, ordinal)`). Read-only; a missing table or a broken JSON
//! gives empty values, never an error. Blocking: call it from a background thread.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::opencode_session::{
    MAX_STEP_CHARS, SessionSummary, billable, cap_chars, open_read_only, parse_model, path_within,
};

/// Entries [`session_activity`] returns at most.
pub const MAX_ACTIVITY_ENTRIES: usize = 200;
/// Characters kept of a text of the agent or of the prompt.
pub const MAX_TEXT_CHARS: usize = 20_000;
/// Characters kept of a tool's command or path.
pub const MAX_DETAIL_CHARS: usize = 2_000;
/// Characters kept of the end of a tool's output.
pub const MAX_OUTPUT_CHARS: usize = 4_000;
/// Assistant messages looked at to find the last tool.
const STEP_MESSAGES: i64 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Ok,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    /// What the session was asked to do (a user message).
    Prompt(String),
    /// What the agent says.
    Text(String),
    Tool {
        name: String,
        /// The command or the path it worked on.
        detail: String,
        state: ToolState,
        exit_code: Option<i64>,
        /// The end of its output, or the error.
        output: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEntry {
    /// Stable between reads.
    pub id: String,
    pub t_ms: i64,
    pub kind: EntryKind,
}

/// The v2 sessions of `roots` updated at or after `since_ms`, and the ids of every v2 session (the
/// old tables must not bring any of them back).
pub(crate) fn summaries(
    conn: &Connection,
    roots: &[String],
    since_ms: i64,
) -> (Vec<SessionSummary>, HashSet<String>) {
    let mut out = Vec::new();
    let mut ids = HashSet::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, parent_id, directory, title, time_created, time_updated,
                cost, tokens_input, tokens_output, tokens_reasoning, model
         FROM session_v2",
    ) else {
        return (out, ids);
    };
    let Ok(mut rows) = stmt.query([]) else {
        return (out, ids);
    };
    while let Ok(Some(r)) = rows.next() {
        let Ok(id) = r.get::<_, String>(0) else {
            continue;
        };
        ids.insert(id.clone());
        let directory: String = r.get(2).unwrap_or_default();
        if !roots.iter().any(|root| path_within(root, &directory)) {
            continue;
        }
        let created: i64 = r.get(4).unwrap_or_default();
        let mut updated: i64 = r.get(5).unwrap_or_default();
        let mut finished = false;
        if let Some((message, kind, at)) = last_message(conn, &id) {
            finished = kind == "idle";
            updated = updated.max(at).max(last_part_ms(conn, &id, &message));
        }
        if updated < since_ms {
            continue;
        }
        let title: Option<String> = r.get(3).unwrap_or_default();
        let title = title.map(|t| t.trim().to_string()).unwrap_or_default();
        let cost: f64 = r.get(6).unwrap_or_default();
        let model: Option<String> = r.get(10).unwrap_or_default();
        out.push(SessionSummary {
            parent_id: r.get(1).unwrap_or_default(),
            directory: PathBuf::from(directory),
            title: if title.is_empty() { id.clone() } else { title },
            model: parse_model(model.as_deref()),
            tokens: billable(
                r.get(7).unwrap_or_default(),
                r.get(8).unwrap_or_default(),
                r.get(9).unwrap_or_default(),
            ),
            cost_usd: (cost > 0.0 && cost.is_finite()).then_some(cost),
            last_step: last_step(conn, &id),
            finish: last_finish(conn, &id),
            finished,
            created_ms: created,
            updated_ms: updated,
            id,
        });
    }
    (out, ids)
}

/// `(id, type, time_updated)` of the newest message of the session.
fn last_message(conn: &Connection, session: &str) -> Option<(String, String, i64)> {
    conn.query_row(
        "SELECT id, type, time_updated FROM session_message
         WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
        [session],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .ok()
    .flatten()
}

fn last_part_ms(conn: &Connection, session: &str, message: &str) -> i64 {
    conn.query_row(
        "SELECT MAX(time_updated) FROM session_part WHERE session_id = ?1 AND message_id = ?2",
        [session, message],
        |r| r.get::<_, Option<i64>>(0),
    )
    .ok()
    .flatten()
    .unwrap_or_default()
}

fn last_finish(conn: &Connection, session: &str) -> Option<String> {
    let data: String = conn
        .query_row(
            "SELECT data FROM session_message
             WHERE session_id = ?1 AND type = 'assistant' ORDER BY seq DESC LIMIT 1",
            [session],
            |r| r.get(0),
        )
        .ok()?;
    let v: Value = serde_json::from_str(&data).ok()?;
    v.get("finish")?.as_str().map(str::to_string)
}

fn last_step(conn: &Connection, session: &str) -> Option<String> {
    let mut messages = conn
        .prepare(
            "SELECT id FROM session_message
             WHERE session_id = ?1 AND type = 'assistant' ORDER BY seq DESC LIMIT ?2",
        )
        .ok()?;
    let ids: Vec<String> = messages
        .query_map(params![session, STEP_MESSAGES], |r| r.get(0))
        .ok()?
        .flatten()
        .collect();
    let mut tools = conn
        .prepare(
            "SELECT data FROM session_part
             WHERE session_id = ?1 AND message_id = ?2 AND type = 'tool' ORDER BY ordinal DESC",
        )
        .ok()?;
    for id in ids {
        let rows = tools
            .query_map([session, id.as_str()], |r| r.get::<_, String>(0))
            .ok()?;
        for data in rows.flatten() {
            let Ok(v) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            let name = v.get("name").and_then(Value::as_str).unwrap_or("tool");
            let detail = detail_of(&v);
            let step = if detail.is_empty() {
                name.to_string()
            } else {
                format!("{name}: {detail}")
            };
            return Some(cap_chars(&store::redact(&step).text, MAX_STEP_CHARS));
        }
    }
    None
}

/// The command, path, pattern or description of a tool part.
fn detail_of(tool: &Value) -> String {
    let input = tool.pointer("/state/input");
    ["command", "path", "pattern", "description"]
        .iter()
        .find_map(|k| input?.get(*k)?.as_str().map(str::trim))
        .unwrap_or_default()
        .to_string()
}

/// Keeps the first (`tail == false`) or last `max` characters, secrets hidden. A wider slice is
/// redacted first, so a secret is not split by the cut and a huge output is not scanned whole.
fn clean(text: &str, max: usize, tail: bool) -> String {
    let take = |s: &str, n: usize| -> String {
        if tail {
            let skip = s.chars().count().saturating_sub(n);
            s.chars().skip(skip).collect()
        } else {
            s.chars().take(n).collect()
        }
    };
    take(&store::redact(&take(text, max * 2)).text, max)
}

fn tool_entry(v: &Value) -> Option<EntryKind> {
    let name = v.get("name").and_then(Value::as_str)?;
    let state = v.get("state");
    let exit_code = v.pointer("/state/metadata/exit").and_then(Value::as_i64);
    let status = match state.and_then(|s| s.get("status")).and_then(Value::as_str) {
        Some("completed") if exit_code.is_some_and(|c| c != 0) => ToolState::Failed,
        Some("completed") => ToolState::Ok,
        Some("error") => ToolState::Failed,
        _ => ToolState::Running,
    };
    let mut output: Vec<&str> = state
        .and_then(|s| s.get("content"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("text")?.as_str())
        .collect();
    if let Some(e) = v.pointer("/state/error/message").and_then(Value::as_str) {
        output.push(e);
    }
    Some(EntryKind::Tool {
        name: name.to_string(),
        detail: clean(&detail_of(v), MAX_DETAIL_CHARS, false),
        state: status,
        exit_code,
        output: clean(&output.join("\n"), MAX_OUTPUT_CHARS, true),
    })
}

fn text_of(data: &str) -> Option<String> {
    let v: Value = serde_json::from_str(data).ok()?;
    let text = v.get("text")?.as_str()?;
    (!text.trim().is_empty()).then(|| text.to_string())
}

fn prompt_entry(id: String, t_ms: i64, data: &str) -> Option<SessionEntry> {
    Some(SessionEntry {
        id,
        t_ms,
        kind: EntryKind::Prompt(clean(&text_of(data)?, MAX_TEXT_CHARS, false)),
    })
}

/// What one session did, oldest first: the prompt, the texts of the agent and its tools (never its
/// reasoning). At most the last [`MAX_ACTIVITY_ENTRIES`], the first prompt always among them.
pub fn session_activity(db: &Path, session_id: &str) -> Vec<SessionEntry> {
    open_read_only(db)
        .and_then(|conn| read_activity(&conn, session_id))
        .unwrap_or_default()
}

fn read_activity(conn: &Connection, session: &str) -> Option<Vec<SessionEntry>> {
    let mut messages = conn
        .prepare(
            "SELECT id, type, time_created, data FROM session_message
             WHERE session_id = ?1 AND type IN ('user', 'assistant') ORDER BY seq DESC LIMIT ?2",
        )
        .ok()?;
    let mut parts = conn
        .prepare(
            "SELECT ordinal, type, time_created, data FROM session_part
             WHERE session_id = ?1 AND message_id = ?2 AND type IN ('text', 'tool')
             ORDER BY ordinal DESC",
        )
        .ok()?;
    let mut rows = messages
        .query(params![session, MAX_ACTIVITY_ENTRIES as i64])
        .ok()?;
    // newest first, reversed at the end
    let mut out: Vec<SessionEntry> = Vec::new();
    while out.len() < MAX_ACTIVITY_ENTRIES {
        let Ok(Some(m)) = rows.next() else {
            break;
        };
        let id: String = m.get(0).ok()?;
        let kind: String = m.get(1).ok()?;
        if kind == "user" {
            let data: String = m.get(3).unwrap_or_default();
            out.extend(prompt_entry(id, m.get(2).unwrap_or_default(), &data));
            continue;
        }
        let mut found = parts.query([session, id.as_str()]).ok()?;
        while out.len() < MAX_ACTIVITY_ENTRIES {
            let Ok(Some(p)) = found.next() else {
                break;
            };
            let ordinal: i64 = p.get(0).unwrap_or_default();
            let part: String = p.get(1).unwrap_or_default();
            let data: String = p.get(3).unwrap_or_default();
            let entry = if part == "text" {
                text_of(&data).map(|t| EntryKind::Text(clean(&t, MAX_TEXT_CHARS, true)))
            } else {
                serde_json::from_str::<Value>(&data)
                    .ok()
                    .and_then(|v| tool_entry(&v))
            };
            out.extend(entry.map(|kind| SessionEntry {
                id: format!("{id}:{ordinal}"),
                t_ms: p.get(2).unwrap_or_default(),
                kind,
            }));
        }
    }
    out.reverse();
    let first = conn
        .query_row(
            "SELECT id, time_created, data FROM session_message
             WHERE session_id = ?1 AND type = 'user' ORDER BY seq LIMIT 1",
            [session],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .ok()
        .and_then(|(id, t, data)| prompt_entry(id, t, &data));
    if let Some(prompt) = first.filter(|p| out.iter().all(|e| e.id != p.id)) {
        if out.len() >= MAX_ACTIVITY_ENTRIES {
            out.remove(0);
        }
        out.insert(0, prompt);
    }
    Some(out)
}
