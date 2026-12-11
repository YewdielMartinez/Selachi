//! "¿En qué me quedé?": a local summary of a stored conversation, computed from the persisted
//! events with no model call. The card that shows it lives in `ui_chat`; this module is pure so
//! the selection rules (last request, last reply, touched files, last error, pending plan) are
//! tested without a UI.
//!
//! [`resume_summary`] returns `None` for a thread with nothing worth resuming (no messages and
//! no plan), so the view can hide the card without extra guesses.

use crate::model::Role;
use crate::state::{touched_paths, Block, Message, Plan, ToolRun, ToolStatus};

/// How much of the last request the card shows before "Ver más".
pub const REQUEST_PREVIEW_CHARS: usize = 200;
/// Maximum lines and characters kept from the last assistant reply.
pub const REPLY_PREVIEW_LINES: usize = 3;
pub const REPLY_PREVIEW_CHARS: usize = 280;
/// Files listed explicitly by the card before "+N más".
pub const FILES_PREVIEW: usize = 8;
/// Pending plan items listed by the card.
pub const PENDING_PREVIEW: usize = 6;

/// Everything the resume card shows. All strings are already trimmed; the request keeps the full
/// text so the card can expand it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeSummary {
    /// Last user message.
    pub last_request: Option<String>,
    /// First lines of the last assistant message.
    pub last_reply: Option<String>,
    /// Distinct paths from edit/write tool runs, in first-touched order.
    pub files: Vec<String>,
    /// Last failed tool call (or agent failure note).
    pub last_error: Option<String>,
    /// Plan items that are not done yet.
    pub pending: Vec<String>,
}

impl ResumeSummary {
    /// Nothing to tell.
    pub fn is_empty(&self) -> bool {
        self.last_request.is_none()
            && self.last_reply.is_none()
            && self.files.is_empty()
            && self.last_error.is_none()
            && self.pending.is_empty()
    }
}

/// Summarizes where the thread stopped. `plan` is the thread's stored checklist (the model keeps
/// it outside the messages).
pub fn resume_summary(messages: &[Message], plan: Option<&Plan>) -> Option<ResumeSummary> {
    if messages.is_empty() {
        return None;
    }

    let last_request = messages
        .iter()
        .rev()
        .find(|m| m.role == Role::User)
        .map(Message::plain_text)
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());

    let last_reply = messages
        .iter()
        .rev()
        .filter(|m| m.role == Role::Assistant && !m.streaming)
        .map(Message::plain_text)
        .map(|t| first_lines(&t, REPLY_PREVIEW_LINES, REPLY_PREVIEW_CHARS))
        .find(|t| !t.is_empty());

    let mut files: Vec<String> = Vec::new();
    for m in messages {
        for run in m.tool_runs() {
            for path in touched_paths(run) {
                let path = path.trim();
                if !path.is_empty() && !files.iter().any(|seen| seen == path) {
                    files.push(path.to_string());
                }
            }
        }
    }

    let last_error = messages.iter().rev().find_map(error_of_message);

    let pending = plan
        .map(|p| {
            p.open_items()
                .map(|i| i.text.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let summary = ResumeSummary {
        last_request,
        last_reply,
        files,
        last_error,
        pending,
    };
    (!summary.is_empty()).then_some(summary)
}

/// The last failure recorded in one message: a failed tool run or a local failure note.
fn error_of_message(m: &Message) -> Option<String> {
    if m.role == Role::System {
        let text = m.plain_text();
        let text = text.trim();
        return (text.starts_with("No se pudo ") || text.starts_with("El agente terminó inesperadamente"))
            .then(|| text.to_string());
    }
    m.blocks.iter().rev().find_map(|b| match b {
        Block::Explored(g) => g.runs.iter().rev().find_map(tool_error),
        Block::Command(run) | Block::Tool(run) => tool_error(run),
        _ => None,
    })
}

fn tool_error(run: &ToolRun) -> Option<String> {
    if run.status != ToolStatus::Failed {
        return None;
    }
    let title = run.title.trim();
    let detail = run
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    Some(match (title.is_empty(), detail) {
        (false, Some(d)) => format!("{title}: {d}"),
        (false, None) => title.to_string(),
        (true, Some(d)) => d.to_string(),
        (true, None) => "Falló una herramienta".to_string(),
    })
}

/// First `max_lines` lines of `text`, trimmed and cut to `max_chars`.
fn first_lines(text: &str, max_lines: usize, max_chars: usize) -> String {
    let joined = text
        .lines()
        .take(max_lines)
        .collect::<Vec<_>>()
        .join("\n");
    ellipsis(joined.trim(), max_chars)
}

/// Trims `text` and cuts it to `max_chars` characters (with `…` when it was cut).
pub fn ellipsis(text: &str, max_chars: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ToolClass;
    use agents_driver::{TaskState, ToolKind};
    use serde_json::json;

    fn message(seq: u32, role: Role, blocks: Vec<Block>) -> Message {
        Message {
            seq,
            role,
            created_ms: i64::from(seq),
            blocks,
            usage: None,
            cost: None,
            attachments: Vec::new(),
            checkpoint: None,
            streaming: false,
        }
    }

    fn text(seq: u32, role: Role, s: &str) -> Message {
        message(seq, role, vec![Block::Text { text: s.into() }])
    }

    fn edit_run(id: &str, path: &str, status: ToolStatus) -> ToolRun {
        ToolRun {
            id: id.into(),
            kind: ToolKind::Edit,
            class: ToolClass::Edit,
            title: "edit".into(),
            input: json!({ "file_path": path }),
            status,
            summary: None,
            started_ms: 0,
            finished_ms: Some(1),
        }
    }

    fn command_run(id: &str, status: ToolStatus, summary: Option<&str>) -> ToolRun {
        ToolRun {
            id: id.into(),
            kind: ToolKind::Command,
            class: ToolClass::Command,
            title: "npm test".into(),
            input: json!({}),
            status,
            summary: summary.map(str::to_string),
            started_ms: 0,
            finished_ms: Some(1),
        }
    }

    #[test]
    fn empty_thread_has_no_summary() {
        assert_eq!(resume_summary(&[], None), None);
        // Thinking only: nothing to resume.
        let only_thinking = message(
            0,
            Role::Assistant,
            vec![Block::Thinking(crate::state::ThinkingBlock {
                text: "pensando".into(),
                collapsed: true,
            })],
        );
        assert_eq!(resume_summary(&[only_thinking], None), None);
    }

    #[test]
    fn last_request_and_reply_are_the_last_turn() {
        let events = vec![
            text(0, Role::User, "primer pedido"),
            text(1, Role::Assistant, "primera respuesta"),
            text(2, Role::User, "arregla el login"),
            text(3, Role::Assistant, "Hecho: revisé el login.\n\nSegunda línea."),
        ];
        let s = resume_summary(&events, None).unwrap();
        assert_eq!(s.last_request.as_deref(), Some("arregla el login"));
        assert_eq!(
            s.last_reply.as_deref(),
            Some("Hecho: revisé el login.\n\nSegunda línea.")
        );
        assert!(s.files.is_empty());
        assert!(s.last_error.is_none());
        assert!(s.pending.is_empty());
    }

    #[test]
    fn files_are_distinct_and_keep_first_touch_order() {
        let events = vec![
            text(0, Role::User, "cambia dos archivos"),
            message(
                1,
                Role::Assistant,
                vec![
                    Block::Tool(edit_run("t1", "src/a.rs", ToolStatus::Ok)),
                    Block::Tool(edit_run("t2", "src/b.rs", ToolStatus::Ok)),
                    Block::Tool(edit_run("t3", "src/a.rs", ToolStatus::Ok)),
                ],
            ),
        ];
        let s = resume_summary(&events, None).unwrap();
        assert_eq!(s.files, vec!["src/a.rs", "src/b.rs"]);
    }

    #[test]
    fn last_failed_call_wins_over_older_errors() {
        let events = vec![
            message(
                0,
                Role::Assistant,
                vec![Block::Command(command_run(
                    "c1",
                    ToolStatus::Failed,
                    Some("boom"),
                ))],
            ),
            text(1, Role::User, "prueba otra vez"),
            message(
                2,
                Role::Assistant,
                vec![
                    Block::Tool(command_run("c2", ToolStatus::Failed, Some("no compila"))),
                    Block::Tool(edit_run("e1", "src/x.rs", ToolStatus::Ok)),
                ],
            ),
        ];
        let s = resume_summary(&events, None).unwrap();
        assert_eq!(s.last_error.as_deref(), Some("npm test: no compila"));
    }

    #[test]
    fn pending_plan_items_and_failure_notes_are_included() {
        let events = vec![text(0, Role::User, "hazlo")];
        let plan = Plan {
            items: vec![
                crate::state::PlanItem {
                    text: "leer".into(),
                    state: TaskState::Done,
                },
                crate::state::PlanItem {
                    text: "escribir el test".into(),
                    state: TaskState::InProgress,
                },
                crate::state::PlanItem {
                    text: "pasar clippy".into(),
                    state: TaskState::Pending,
                },
            ],
        };
        let s = resume_summary(&events, Some(&plan)).unwrap();
        assert_eq!(s.pending, vec!["escribir el test", "pasar clippy"]);

        let noisy = vec![
            text(0, Role::User, "hazlo"),
            text(1, Role::System, "No se pudo abrir el archivo: permiso denegado"),
        ];
        let s = resume_summary(&noisy, None).unwrap();
        assert_eq!(
            s.last_error.as_deref(),
            Some("No se pudo abrir el archivo: permiso denegado")
        );
    }

    #[test]
    fn ellipsis_is_char_safe() {
        assert_eq!(ellipsis("  hola  ", 10), "hola");
        assert_eq!(ellipsis("abcdef", 3), "ab…");
        assert_eq!(ellipsis("año", 2), "a…");
    }
}
