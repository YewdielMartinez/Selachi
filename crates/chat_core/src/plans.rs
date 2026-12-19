//! The plans the agents proposed (`ExitPlanMode`) across threads, for the «Planes» panel: one
//! [`PlanSummary`] per plan with its version inside the thread, its approval status and a title.
//! Pure functions over the decoded messages; `ChatStore::list_plans` feeds them.

use std::path::PathBuf;

use serde_json::Value;

use crate::model::{ThreadId, ThreadRecord};
use crate::state::{ApprovalState, Block, Message};

/// Tool name of a plan proposal (Claude's `ExitPlanMode`), compared ignoring ASCII case.
pub const PLAN_TOOL: &str = "ExitPlanMode";

/// Longest title kept, in characters.
const TITLE_CHARS: usize = 80;

/// Where a plan stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatus {
    /// Proposed and not answered yet (also a plan whose question expired with the turn).
    Pending,
    /// «Aceptar y construir» (or an always-allow).
    Approved,
    /// «Seguir refinando»: the user refused it with comments and no newer plan came yet.
    Refining,
    /// A newer plan exists in the same thread and this one was never approved.
    Superseded,
}

/// A plan found in a thread.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanSummary {
    pub thread_id: ThreadId,
    pub thread_title: String,
    pub project_root: PathBuf,
    /// Seq of the message holding the plan (to jump to).
    pub seq: u32,
    /// 1-based nth plan of its thread.
    pub version: u32,
    pub status: PlanStatus,
    pub created_ms: i64,
    /// First Markdown heading, else the first non-empty line, trimmed to ~80 characters.
    pub title: String,
    /// Lowercased plan text, kept for the query match only.
    body_lc: String,
}

impl PlanSummary {
    /// Case-insensitive substring over the plan title, its body and the thread title. An empty
    /// query matches everything.
    pub fn matches(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        q.is_empty()
            || self.body_lc.contains(&q)
            || self.title.to_lowercase().contains(&q)
            || self.thread_title.to_lowercase().contains(&q)
    }
}

/// Text of an `ExitPlanMode` input: the `plan` string or an array of steps.
fn plan_text(input: &Value) -> Option<String> {
    let value = input.get("plan").or_else(|| input.get("steps"))?;
    let step = |v: &Value| -> String {
        match v {
            Value::String(s) => s.clone(),
            other => ["step", "text", "content", "title"]
                .iter()
                .find_map(|k| other.get(*k).and_then(Value::as_str))
                .map(str::to_string)
                .unwrap_or_else(|| other.to_string()),
        }
    };
    let text = match value {
        Value::Array(a) => a
            .iter()
            .map(step)
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        other => step(other),
    };
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// First Markdown heading of the plan, else its first non-empty line, markers stripped.
fn plan_title(text: &str) -> String {
    let clean = |l: &str| l.trim_start_matches('#').trim().to_string();
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with('#') && !clean(l).is_empty())
        .map(clean)
        .or_else(|| {
            text.lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(clean)
        })
        .unwrap_or_default();
    let mut out: String = line.chars().take(TITLE_CHARS).collect();
    if line.chars().count() > TITLE_CHARS {
        out.push('…');
    }
    out
}

/// The plans of one thread, oldest first, with versions and statuses.
pub fn thread_plans(thread: &ThreadRecord, messages: &[Message]) -> Vec<PlanSummary> {
    struct Found {
        seq: u32,
        created_ms: i64,
        text: String,
        approval: Option<ApprovalState>,
    }
    let mut found: Vec<Found> = Vec::new();
    for m in messages {
        for b in &m.blocks {
            match b {
                Block::Tool(run)
                    if matches!(&run.kind, agents_driver::ToolKind::Other(n)
                        if n.eq_ignore_ascii_case(PLAN_TOOL)) =>
                {
                    if let Some(text) = plan_text(&run.input) {
                        let created_ms = if run.started_ms > 0 {
                            run.started_ms
                        } else {
                            m.created_ms
                        };
                        found.push(Found {
                            seq: m.seq,
                            created_ms,
                            text,
                            approval: None,
                        });
                    }
                }
                // The first plan approval after a plan (before the next one) belongs to it.
                Block::Approval(a) if a.tool.eq_ignore_ascii_case(PLAN_TOOL) => {
                    if let Some(last) = found.last_mut().filter(|l| l.approval.is_none()) {
                        last.approval = Some(a.state);
                    }
                }
                _ => {}
            }
        }
    }
    let total = found.len();
    found
        .into_iter()
        .enumerate()
        .map(|(i, f)| {
            let newer = i + 1 < total;
            let status = match f.approval {
                Some(ApprovalState::Allowed | ApprovalState::AlwaysAllowed) => PlanStatus::Approved,
                _ if newer => PlanStatus::Superseded,
                Some(ApprovalState::Denied) => PlanStatus::Refining,
                _ => PlanStatus::Pending,
            };
            PlanSummary {
                thread_id: thread.id,
                thread_title: thread.display_title().to_string(),
                project_root: thread.project_root.clone(),
                seq: f.seq,
                version: i as u32 + 1,
                status,
                created_ms: f.created_ms,
                title: plan_title(&f.text),
                body_lc: f.text.to_lowercase(),
            }
        })
        .collect()
}

/// Sorts newest first.
pub(crate) fn sort_newest_first(plans: &mut [PlanSummary]) {
    plans.sort_by_key(|p| std::cmp::Reverse((p.created_ms, p.thread_id, p.seq)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Role, ThreadStatus};
    use crate::state::{ApprovalRow, ToolClass, ToolRun, ToolStatus};
    use agents_driver::{AgentKind, ToolKind};
    use serde_json::json;

    fn thread(id: i64, title: &str) -> ThreadRecord {
        ThreadRecord {
            id: ThreadId(id),
            title: title.into(),
            project_root: PathBuf::from("C:/p"),
            worktree_path: None,
            agent: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            permission: agents_driver::PermissionMode::Ask,
            status: ThreadStatus::Idle,
            created_ms: 1,
            updated_ms: 1,
            agent_session_id: None,
            archived: false,
            pinned: false,
            checkpoint_before_turn: false,
            link: Default::default(),
        }
    }

    fn plan_block(plan: Value) -> Block {
        Block::Tool(ToolRun {
            id: "p".into(),
            kind: ToolKind::Other("ExitPlanMode".into()),
            class: ToolClass::Other,
            title: "ExitPlanMode".into(),
            input: plan,
            status: ToolStatus::Ok,
            summary: None,
            started_ms: 0,
            finished_ms: None,
        })
    }

    fn approval(state: ApprovalState) -> Block {
        Block::Approval(ApprovalRow {
            request_id: "r".into(),
            tool: "ExitPlanMode".into(),
            detail: String::new(),
            state,
            received_ms: 0,
            decided_ms: None,
        })
    }

    fn msg(seq: u32, created_ms: i64, blocks: Vec<Block>) -> Message {
        Message {
            seq,
            role: Role::Assistant,
            created_ms,
            blocks,
            usage: None,
            cost: None,
            attachments: Vec::new(),
            checkpoint: None,
            streaming: false,
        }
    }

    #[test]
    fn titles_prefer_headings_and_are_trimmed() {
        assert_eq!(
            plan_title("intro\n\n## Migrar la base\n- a"),
            "Migrar la base"
        );
        assert_eq!(plan_title("\n  Primero esto\nluego"), "Primero esto");
        let long = format!("# {}", "x".repeat(200));
        assert_eq!(plan_title(&long).chars().count(), TITLE_CHARS + 1);
        assert_eq!(thread_plans(&thread(1, "t"), &[]).len(), 0);
    }

    #[test]
    fn versions_statuses_and_steps_arrays() {
        let msgs = vec![
            msg(
                1,
                10,
                vec![
                    plan_block(json!({"plan": "# Uno"})),
                    approval(ApprovalState::Denied),
                ],
            ),
            msg(
                3,
                20,
                vec![
                    plan_block(json!({"plan": "# Dos"})),
                    approval(ApprovalState::Allowed),
                ],
            ),
            msg(
                5,
                30,
                vec![plan_block(json!({"steps": ["a", {"step": "b"}]}))],
            ),
            msg(
                7,
                40,
                vec![
                    plan_block(json!({"plan": "# Cuatro"})),
                    approval(ApprovalState::Pending),
                ],
            ),
        ];
        let plans = thread_plans(&thread(1, "Hilo"), &msgs);
        let got: Vec<_> = plans.iter().map(|p| (p.version, p.seq, p.status)).collect();
        assert_eq!(
            got,
            vec![
                (1, 1, PlanStatus::Superseded),
                (2, 3, PlanStatus::Approved),
                (3, 5, PlanStatus::Superseded),
                (4, 7, PlanStatus::Pending),
            ]
        );
        assert_eq!(plans[2].title, "a");
        // Alone, a refused plan is "refining".
        let one = thread_plans(&thread(1, "t"), &msgs[..1]);
        assert_eq!(one[0].status, PlanStatus::Refining);
    }

    #[test]
    fn matches_title_body_and_thread_title_ignoring_case() {
        let msgs = vec![msg(
            1,
            1,
            vec![plan_block(json!({"plan": "# Uno\n\nMigrar TABLAS"}))],
        )];
        let p = &thread_plans(&thread(1, "Backend Ñandú"), &msgs)[0];
        assert!(p.matches("") && p.matches("tablas") && p.matches("UNO") && p.matches("ñandú"));
        assert!(!p.matches("frontend"));
    }
}
