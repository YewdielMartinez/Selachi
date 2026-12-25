//! Agent artifacts shown as their own cards in the conversation instead of raw tool JSON: the
//! plan the agent proposes (`ExitPlanMode`) and its task list (`TodoWrite`). Also the inline
//! comment flow ("Comentar") that turns user notes into one quoted message for the agent.
//!
//! Detection and comment formatting are pure and tested; the cards only paint.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use agents_driver::{PermissionMode, TaskState};
use chat_core::{ApprovalState, Block, Message, ToolRun};
use gpui::{
    AnyElement, ClickEvent, Context, Entity, FontWeight, IntoElement, ParentElement as _,
    SharedString, Styled as _, Subscription, Window, div, prelude::*, px,
};
use serde_json::Value;
use theme::{Radius, Theme};
use ui_kit::{Button, Icon, IconButton, TextField, TextFieldEvent, icon};

use crate::chat_view::ChatView;
use crate::rows::{RowKey, RowKind};

pub const PLAN_TOOL: &str = "ExitPlanMode";
pub const TODO_TOOL: &str = "TodoWrite";

/// Sent to the agent when the user refines a plan without writing comments.
pub const REFINE_FALLBACK: &str =
    "El usuario quiere seguir refinando el plan; espera sus comentarios.";

// ---------------------------------------------------------------------------
// Pure extraction
// ---------------------------------------------------------------------------

/// One task of a `TodoWrite` state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoItem {
    pub text: String,
    pub state: TaskState,
}

impl TodoItem {
    pub fn done(&self) -> bool {
        self.state == TaskState::Done
    }
}

/// The artifact a tool call represents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArtifactSpec {
    Plan {
        markdown: String,
        /// 1 for the first plan of the thread, 2 for the next...
        version: u32,
    },
    Todos {
        items: Vec<TodoItem>,
        /// Only the latest `TodoWrite` state is expanded; older ones fold to one line.
        latest: bool,
    },
}

/// Artifact specs found in a conversation, keyed by `(message seq, block index)`.
#[derive(Clone, Debug, Default)]
pub struct ArtifactIndex {
    by_pos: HashMap<(u32, u16), ArtifactSpec>,
    /// Messages that contain at least one artifact (their rows are rebuilt every frame: a newer
    /// `TodoWrite` collapses the older cards even though those messages did not change).
    pub seqs: HashSet<u32>,
}

impl ArtifactIndex {
    pub fn get(&self, seq: u32, ix: u16) -> Option<&ArtifactSpec> {
        self.by_pos.get(&(seq, ix))
    }

    pub fn contains_seq(&self, seq: u32) -> bool {
        self.seqs.contains(&seq)
    }
}

fn run_name(run: &ToolRun) -> Option<&str> {
    match &run.kind {
        agents_driver::ToolKind::Other(name) => Some(name.as_str()),
        _ => None,
    }
}

pub fn is_plan_run(run: &ToolRun) -> bool {
    run_name(run).is_some_and(|n| n.eq_ignore_ascii_case(PLAN_TOOL))
}

pub fn is_todo_run(run: &ToolRun) -> bool {
    run_name(run).is_some_and(|n| n.eq_ignore_ascii_case(TODO_TOOL))
}

/// Markdown of an `ExitPlanMode` input (`plan` string or an array of steps).
pub fn plan_markdown(input: &Value) -> Option<String> {
    let value = input.get("plan").or_else(|| input.get("steps"))?;
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|step| match step {
                Value::String(s) => s.clone(),
                other => step_text(other),
            })
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        other => step_text(other),
    };
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn step_text(v: &Value) -> String {
    ["step", "text", "content", "title"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| v.to_string())
}

/// Tasks of a `TodoWrite` input.
pub fn todo_items(input: &Value) -> Vec<TodoItem> {
    let Some(todos) = input.get("todos").and_then(Value::as_array) else {
        return Vec::new();
    };
    todos
        .iter()
        .filter_map(|t| {
            let text = t
                .get("content")
                .or_else(|| t.get("text"))
                .and_then(Value::as_str)?
                .trim()
                .to_string();
            if text.is_empty() {
                return None;
            }
            let state = match t.get("status").and_then(Value::as_str) {
                Some("completed") => TaskState::Done,
                Some("in_progress") => TaskState::InProgress,
                _ => TaskState::Pending,
            };
            Some(TodoItem { text, state })
        })
        .collect()
}

/// Walks the conversation in order, numbering the plans and marking the latest task list.
pub fn collect(messages: &[Message]) -> ArtifactIndex {
    let mut index = ArtifactIndex::default();
    let mut plans = 0u32;
    let mut todo_positions: Vec<(u32, u16)> = Vec::new();
    let mut pending: Vec<((u32, u16), Vec<TodoItem>)> = Vec::new();
    for m in messages {
        for (bi, b) in m.blocks.iter().enumerate() {
            let Block::Tool(run) = b else { continue };
            let ix = bi as u16;
            if is_plan_run(run) {
                if let Some(markdown) = plan_markdown(&run.input) {
                    plans += 1;
                    index.by_pos.insert(
                        (m.seq, ix),
                        ArtifactSpec::Plan {
                            markdown,
                            version: plans,
                        },
                    );
                    index.seqs.insert(m.seq);
                }
            } else if is_todo_run(run) {
                let items = todo_items(&run.input);
                if items.is_empty() {
                    continue;
                }
                index.seqs.insert(m.seq);
                todo_positions.push((m.seq, ix));
                pending.push(((m.seq, ix), items));
            }
        }
    }
    let latest = todo_positions.last().copied();
    for (pos, items) in pending {
        index.by_pos.insert(
            pos,
            ArtifactSpec::Todos {
                items,
                latest: Some(pos) == latest,
            },
        );
    }
    index
}

// ---------------------------------------------------------------------------
// Comment message
// ---------------------------------------------------------------------------

/// A comment waiting to be sent, attached to the line it quotes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingComment {
    pub line: String,
    pub comment: String,
}

/// One user message quoting every commented line with its note:
///
/// ```text
/// > line
/// note
///
/// > other line
/// other note
/// ```
pub fn comments_message(comments: &[PendingComment]) -> String {
    comments
        .iter()
        .filter(|c| !c.comment.trim().is_empty())
        .map(|c| {
            let quoted = c
                .line
                .lines()
                .map(|l| format!("> {l}"))
                .collect::<Vec<_>>()
                .join("\n");
            format!("{quoted}\n{}", c.comment.trim())
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Splits markdown into commentable blocks: paragraphs, headings, quotes, and one block per list
/// item (code fences are kept whole).
pub fn split_markdown(md: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut fence = false;
    for line in md.lines() {
        let line = line.trim_end();
        if line.trim_start().starts_with("```") {
            fence = !fence;
            cur.push_str(line);
            cur.push('\n');
            continue;
        }
        if fence {
            cur.push_str(line);
            cur.push('\n');
            continue;
        }
        let starts = is_block_start(line);
        if (line.trim().is_empty() || starts) && !cur.trim().is_empty() {
            out.push(cur.trim_end().to_string());
            cur.clear();
        }
        if !line.trim().is_empty() {
            cur.push_str(line);
            cur.push('\n');
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim_end().to_string());
    }
    out
}

fn is_block_start(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with('#')
        || t.starts_with("> ")
        || t.starts_with("- ")
        || t.starts_with("* ")
        || t.starts_with("+ ")
        || numbered_item(t)
}

fn numbered_item(t: &str) -> bool {
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    digits > 0 && t[digits..].starts_with(". ") || digits > 0 && t[digits..].starts_with(") ")
}

// ---------------------------------------------------------------------------
// In-memory comment state (pending until sent)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct CommentState {
    target: Option<String>,
    draft: String,
    field: Option<Entity<TextField>>,
    _sub: Option<Subscription>,
    pending: Vec<PendingComment>,
}

thread_local! {
    static COMMENTS: RefCell<HashMap<(i64, u32, u16), CommentState>> =
        RefCell::new(HashMap::new());
}

fn state_key(thread: i64, key: &RowKey) -> Option<(i64, u32, u16)> {
    match key {
        RowKey::Block(seq, ix) => Some((thread, *seq, *ix)),
        _ => None,
    }
}

fn pending_of(k: (i64, u32, u16)) -> Vec<PendingComment> {
    COMMENTS.with(|m| {
        m.borrow()
            .get(&k)
            .map(|s| s.pending.clone())
            .unwrap_or_default()
    })
}

fn target_of(k: (i64, u32, u16)) -> Option<String> {
    COMMENTS.with(|m| m.borrow().get(&k).and_then(|s| s.target.clone()))
}

fn field_of(k: (i64, u32, u16)) -> Option<Entity<TextField>> {
    COMMENTS.with(|m| m.borrow().get(&k).and_then(|s| s.field.clone()))
}

impl ChatView {
    fn comment_key(&self, key: &RowKey) -> Option<(i64, u32, u16)> {
        let thread = self.thread_id()?;
        state_key(thread.0, key)
    }

    /// Re-measures the row of an artifact after its comment state changed (its height may change).
    fn refresh_comment_row(&mut self, k: (i64, u32, u16), cx: &mut Context<Self>) {
        let key = RowKey::Block(k.1, k.2);
        self.refresh_row(&key, cx);
    }

    /// "Comentar" pressed on a line: remember the target and show its inline field.
    pub(crate) fn start_comment(
        &mut self,
        key: &RowKey,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(k) = self.comment_key(key) else {
            return;
        };
        let theme = self.theme;
        let field = match field_of(k) {
            Some(f) => f,
            None => {
                let field = cx.new(|cx| {
                    TextField::new(theme, cx)
                        .bare()
                        .placeholder("Escribe un comentario…")
                });
                let sub = cx.subscribe(&field, move |this, field, ev: &TextFieldEvent, cx| {
                    this.on_comment_event(k, &field, ev, cx)
                });
                COMMENTS.with(|m| {
                    let mut b = m.borrow_mut();
                    let s = b.entry(k).or_default();
                    s.field = Some(field.clone());
                    s._sub = Some(sub);
                });
                field
            }
        };
        COMMENTS.with(|m| {
            let mut b = m.borrow_mut();
            let s = b.entry(k).or_default();
            s.target = Some(target);
            s.draft.clear();
        });
        field.update(cx, |f, cx| f.set_text("", cx));
        field.read(cx).focus(window);
        self.refresh_comment_row(k, cx);
    }

    fn on_comment_event(
        &mut self,
        k: (i64, u32, u16),
        field: &Entity<TextField>,
        ev: &TextFieldEvent,
        cx: &mut Context<Self>,
    ) {
        match ev {
            TextFieldEvent::Changed => {
                let text = field.read(cx).text().to_string();
                COMMENTS.with(|m| {
                    if let Some(s) = m.borrow_mut().get_mut(&k) {
                        s.draft = text;
                    }
                });
            }
            TextFieldEvent::Submit => self.commit_comment(k, cx),
            TextFieldEvent::Cancel => self.cancel_comment_key(k, cx),
            _ => {}
        }
    }

    fn commit_comment(&mut self, k: (i64, u32, u16), cx: &mut Context<Self>) {
        let (target, draft) = COMMENTS.with(|m| {
            let mut b = m.borrow_mut();
            let Some(s) = b.get_mut(&k) else {
                return (None, String::new());
            };
            (s.target.clone(), s.draft.clone())
        });
        let (Some(line), draft) = (target, draft) else {
            return;
        };
        if draft.trim().is_empty() {
            return;
        }
        COMMENTS.with(|m| {
            let mut b = m.borrow_mut();
            let s = b.entry(k).or_default();
            s.pending.push(PendingComment {
                line,
                comment: draft.trim().to_string(),
            });
            s.target = None;
            s.draft.clear();
        });
        if let Some(field) = field_of(k) {
            field.update(cx, |f, cx| f.set_text("", cx));
        }
        self.refresh_comment_row(k, cx);
    }

    fn cancel_comment_key(&mut self, k: (i64, u32, u16), cx: &mut Context<Self>) {
        COMMENTS.with(|m| {
            if let Some(s) = m.borrow_mut().get_mut(&k) {
                s.target = None;
                s.draft.clear();
            }
        });
        if let Some(field) = field_of(k) {
            field.update(cx, |f, cx| f.set_text("", cx));
        }
        self.refresh_comment_row(k, cx);
    }

    /// "Enviar comentarios (N)": one user message quoting every pending line + note.
    pub(crate) fn send_artifact_comments(&mut self, key: &RowKey, cx: &mut Context<Self>) {
        let Some(k) = self.comment_key(key) else {
            return;
        };
        let pending = pending_of(k);
        let text = comments_message(&pending);
        if text.trim().is_empty() {
            return;
        }
        // A plan waiting for approval takes its comments as the refusal's message.
        if let Some(request_id) = self.pending_plan_approval(key) {
            self.refine_plan(key, &request_id, cx);
            return;
        }
        COMMENTS.with(|m| {
            if let Some(s) = m.borrow_mut().get_mut(&k) {
                s.pending.clear();
                s.target = None;
            }
        });
        self.send(text, Vec::new(), cx);
        self.refresh_comment_row(k, cx);
    }

    /// The `ExitPlanMode` approval of the plan row `key` while it is still waiting for an answer.
    fn pending_plan_approval(&self, key: &RowKey) -> Option<String> {
        self.rows.iter().find_map(|r| match &r.kind {
            RowKind::Plan {
                approval: Some((id, ApprovalState::Pending)),
                ..
            } if &r.key == key => Some(id.clone()),
            _ => None,
        })
    }

    /// Whether some plan card owns the approval `request_id` (its row then paints nothing).
    pub(crate) fn plan_owns_approval(&self, request_id: &str) -> bool {
        self.rows.iter().any(|r| {
            matches!(&r.kind, RowKind::Plan { approval: Some((id, _)), .. } if id == request_id)
        })
    }

    /// "Aceptar y construir": the thread moves to the edit mode and the plan is allowed.
    pub(crate) fn accept_plan(&mut self, key: &RowKey, request_id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        if let Err(e) = rt.accept_plan(request_id, PermissionMode::AcceptEdits) {
            self.set_notice(format!("No se pudo aprobar el plan: {e}"), cx);
            return;
        }
        self.pending_perm = Some(PermissionMode::AcceptEdits);
        self.cstate_dirty = true;
        self.refresh_row(key, cx);
    }

    /// "Seguir refinando": refuses the plan with the pending comments (or a stock line) as the
    /// reason, so the agent revises it instead of building.
    pub(crate) fn refine_plan(&mut self, key: &RowKey, request_id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        let k = self.comment_key(key);
        let text = k
            .map(|k| comments_message(&pending_of(k)))
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| REFINE_FALLBACK.to_string());
        if let Err(e) = rt.reject_with_message(request_id, &text) {
            self.set_notice(format!("No se pudo enviar al agente: {e}"), cx);
            return;
        }
        if let Some(k) = k {
            COMMENTS.with(|m| {
                if let Some(s) = m.borrow_mut().get_mut(&k) {
                    s.pending.clear();
                    s.target = None;
                    s.draft.clear();
                }
            });
        }
        self.snap_bottom = true;
        self.refresh_row(key, cx);
    }

    fn remove_comment(&mut self, k: (i64, u32, u16), at: usize, cx: &mut Context<Self>) {
        COMMENTS.with(|m| {
            if let Some(s) = m.borrow_mut().get_mut(&k)
                && at < s.pending.len()
            {
                s.pending.remove(at);
            }
        });
        self.refresh_comment_row(k, cx);
    }

    // -----------------------------------------------------------------------
    // Painting
    // -----------------------------------------------------------------------

    /// The card of a plan artifact: collapsible markdown with per-block comments.
    pub(crate) fn plan_artifact_el(
        &mut self,
        key: &RowKey,
        markdown: &str,
        version: u32,
        approval: Option<(String, ApprovalState)>,
        expanded: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let id = crate::row_view::row_id(key);
        let toggle_key = key.clone();
        let send_key = key.clone();
        let k = self.comment_key(key);
        let pending = k.map(pending_of).unwrap_or_default();
        let target = k.and_then(target_of);

        let mut card = div()
            .id(("artifact-plan", id))
            .debug_selector(move || format!("artifact-plan-{id}"))
            .w_full()
            .min_w_0()
            .my(px(6.0))
            .rounded(px(Radius::MD))
            .border_1()
            .border_color(c.outline_soft)
            .bg(c.surface_1)
            .flex()
            .flex_col()
            .overflow_hidden();

        let task_text = markdown.to_string();
        let status = match approval.as_ref().map(|a| a.1) {
            Some(ApprovalState::Pending) => Some(("Listo para revisar", c.accent)),
            Some(ApprovalState::Allowed | ApprovalState::AlwaysAllowed) => {
                Some(("Aprobado", c.success))
            }
            Some(ApprovalState::Denied) => Some(("Descartado", c.muted)),
            _ => None,
        };
        let head = div()
            .id(("plan-head", id))
            .w_full()
            .px(px(12.0))
            .py(px(9.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(&toggle_key, cx)))
            .child(icon(
                if expanded {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                14.0,
                c.muted,
            ))
            .child(icon(Icon::Stage, 16.0, c.accent))
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child("Plan"),
            )
            .when(version > 1, |d| {
                d.child(
                    div()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(Radius::CHIP))
                        .bg(c.surface_3)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(SharedString::from(format!("v{version}"))),
                )
            })
            .when_some(status, |d, (label, color)| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(color)
                        .child(label),
                )
            })
            .child(div().flex_1().min_w_0())
            .child(
                div()
                    .debug_selector(move || format!("plan-task-{id}"))
                    .flex_none()
                    .child(
                        Button::ghost(format!("plan-task-btn-{id}"), &t, "Crear tarea")
                            .icon(Icon::Task)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                // The header behind it folds the card.
                                cx.stop_propagation();
                                this.create_task(task_text.clone(), cx)
                            })),
                    ),
            );
        card = card.child(head);

        if expanded {
            for (i, block) in split_markdown(markdown).into_iter().enumerate() {
                let belongs = target.as_deref() == Some(block.as_str());
                let group = format!("plan-comment-{id}-{i}");
                let body = crate::md::render_md(
                    &crate::md::parse_markdown(&block),
                    t,
                    id.wrapping_add(i.wrapping_mul(7919)),
                );
                let start_key = key.clone();
                let start_text = block.clone();
                let comment_btn = div()
                    .flex_none()
                    .opacity(0.0)
                    .group_hover(group.clone(), |s| s.opacity(1.0))
                    .child(
                        IconButton::new(format!("plan-comment-btn-{id}-{i}"), &t, Icon::Note)
                            .size(22.0)
                            .tooltip("Comentar esta línea")
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.start_comment(&start_key, start_text.clone(), window, cx)
                            })),
                    );
                card = card.child(
                    div()
                        .group(group)
                        .w_full()
                        .min_w_0()
                        .px(px(12.0))
                        .py(px(2.0))
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.0))
                        .child(div().flex_1().min_w_0().child(body))
                        .child(comment_btn),
                );
                if belongs && let Some(k) = k {
                    card = card.child(self.inline_comment_el(k, &t, id, cx));
                }
            }
        }
        let waiting = match &approval {
            Some((rid, ApprovalState::Pending)) => Some(rid.clone()),
            _ => None,
        };

        if let Some(k) = k {
            card =
                card.children(self.comment_chips(k, &t, id, cx))
                    .when(!pending.is_empty(), |d| {
                        d.child(
                            div().w_full().px(px(12.0)).pb(px(10.0)).child(
                                Button::primary(
                                    format!("plan-send-comments-{id}"),
                                    &t,
                                    format!("Enviar comentarios ({})", pending.len()),
                                )
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| {
                                        this.send_artifact_comments(&send_key, cx)
                                    },
                                )),
                            ),
                        )
                    });
        }
        if let Some(rid) = waiting {
            let (accept_key, refine_key) = (key.clone(), key.clone());
            let (accept_id, refine_id) = (rid.clone(), rid);
            card = card.child(
                div()
                    .debug_selector(move || format!("plan-actions-{id}"))
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::primary(format!("plan-accept-{id}"), &t, "Aceptar y construir")
                            .icon(Icon::Check)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.accept_plan(&accept_key, &accept_id, cx)
                            })),
                    )
                    .child(
                        Button::tonal(format!("plan-refine-{id}"), &t, "Seguir refinando")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.refine_plan(&refine_key, &refine_id, cx)
                            })),
                    ),
            );
        }
        card.into_any_element()
    }

    /// The card of a task list: progress and status icons; only the latest one lists its tasks.
    pub(crate) fn todos_artifact_el(
        &mut self,
        key: &RowKey,
        items: &[TodoItem],
        latest: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let id = crate::row_view::row_id(key);
        let send_key = key.clone();
        let done = items.iter().filter(|i| i.done()).count();
        let pending = self.comment_key(key).map(pending_of).unwrap_or_default();
        let target = self.comment_key(key).and_then(target_of);

        let mut card = div()
            .id(("artifact-todos", id))
            .debug_selector(move || format!("artifact-todos-{id}"))
            .w_full()
            .min_w_0()
            .my(px(6.0))
            .rounded(px(Radius::MD))
            .border_1()
            .border_color(c.outline_soft)
            .bg(c.surface_1)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(9.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon(Icon::Task, 16.0, c.accent))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child("Tareas"),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(Radius::CHIP))
                            .bg(c.surface_3)
                            .text_size(px(ty.ui_size_xs))
                            .text_color(if done == items.len() {
                                c.success
                            } else {
                                c.muted
                            })
                            .child(SharedString::from(format!("{done}/{}", items.len()))),
                    )
                    .when(!latest, |d| {
                        d.child(
                            div()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.outline)
                                .child("(anterior)"),
                        )
                    }),
            );

        if latest {
            let k = self.comment_key(key);
            for (i, item) in items.iter().enumerate() {
                let group = format!("todo-comment-{id}-{i}");
                let lead: AnyElement = match item.state {
                    TaskState::Done => icon(Icon::CheckCircle, 14.0, c.success).into_any_element(),
                    TaskState::InProgress => ui_kit::Spinner::new(c.accent).into_any_element(),
                    TaskState::Pending => icon(Icon::Dots, 14.0, c.outline).into_any_element(),
                };
                let color = if item.done() { c.muted } else { c.text };
                let start_key = key.clone();
                let start_text = item.text.clone();
                let btn = div()
                    .flex_none()
                    .opacity(0.0)
                    .group_hover(group.clone(), |s| s.opacity(1.0))
                    .child(
                        IconButton::new(format!("todo-comment-btn-{id}-{i}"), &t, Icon::Note)
                            .size(20.0)
                            .tooltip("Comentar esta tarea")
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.start_comment(&start_key, start_text.clone(), window, cx)
                            })),
                    );
                card = card.child(
                    div()
                        .group(group)
                        .w_full()
                        .min_w_0()
                        .px(px(12.0))
                        .py(px(3.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().flex_none().child(lead))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(ty.ui_size_md))
                                .text_color(color)
                                .child(SharedString::from(item.text.clone())),
                        )
                        .child(btn),
                );
                if target.as_deref() == Some(item.text.as_str())
                    && let Some(k) = k
                {
                    card = card.child(self.inline_comment_el(k, &t, id + 1, cx));
                }
            }
        }
        if let Some(k) = self.comment_key(key) {
            card = card.children(self.comment_chips(k, &t, id + 2, cx)).when(
                !pending.is_empty(),
                |d| {
                    d.child(
                        div().w_full().px(px(12.0)).pb(px(10.0)).child(
                            Button::primary(
                                format!("todo-send-comments-{id}"),
                                &t,
                                format!("Enviar comentarios ({})", pending.len()),
                            )
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    this.send_artifact_comments(&send_key, cx)
                                },
                            )),
                        ),
                    )
                },
            );
        }
        card.into_any_element()
    }

    fn inline_comment_el(
        &mut self,
        k: (i64, u32, u16),
        t: &Theme,
        id: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = t.colors;
        let Some(field) = field_of(k) else {
            return div().into_any_element();
        };
        let k2 = k;
        div()
            .w_full()
            .min_w_0()
            .px(px(12.0))
            .py(px(6.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .rounded(px(Radius::SM))
                    .border_1()
                    .border_color(c.accent)
                    .bg(c.surface_2)
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_size(px(t.typography.ui_size_sm))
                    .child(field),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        Button::tonal(format!("comment-save-{id}"), t, "Añadir").on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.commit_comment(k2, cx)
                            }),
                        ),
                    )
                    .child(
                        Button::ghost(format!("comment-cancel-{id}"), t, "Cancelar").on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.cancel_comment_key(k2, cx)
                            }),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn comment_chips(
        &mut self,
        k: (i64, u32, u16),
        t: &Theme,
        id: usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let c = t.colors;
        let ty = t.typography;
        let pending = pending_of(k);
        if pending.is_empty() {
            return Vec::new();
        }
        pending
            .into_iter()
            .enumerate()
            .map(|(i, cm)| {
                let line = cm.line.lines().next().unwrap_or("").to_string();
                div()
                    .w_full()
                    .min_w_0()
                    .mx(px(12.0))
                    .my(px(2.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(Radius::SM))
                    .bg(c.surface_2)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon(Icon::Note, 12.0, c.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(SharedString::from(format!(
                                "«{}» — {}",
                                chat_core::resume::ellipsis(&line, 80),
                                chat_core::resume::ellipsis(&cm.comment, 80)
                            ))),
                    )
                    .child(
                        IconButton::new(format!("comment-remove-{id}-{i}"), t, Icon::Close)
                            .size(18.0)
                            .tooltip("Quitar comentario")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.remove_comment(k, i, cx)
                            })),
                    )
                    .into_any_element()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::RowKey;
    use agents_driver::ToolKind;
    use chat_core::state::{ToolClass, ToolStatus};
    use serde_json::json;

    fn run(name: &str, input: Value) -> ToolRun {
        ToolRun {
            id: "t".into(),
            kind: ToolKind::Other(name.into()),
            class: ToolClass::Other,
            title: name.into(),
            input,
            status: ToolStatus::Ok,
            summary: None,
            started_ms: 0,
            finished_ms: Some(1),
        }
    }

    fn msg(seq: u32, runs: Vec<ToolRun>) -> Message {
        Message {
            seq,
            role: chat_core::Role::Assistant,
            created_ms: 0,
            blocks: runs.into_iter().map(Block::Tool).collect(),
            usage: None,
            cost: None,
            attachments: Vec::new(),
            checkpoint: None,
            streaming: false,
        }
    }

    #[test]
    fn plan_markdown_reads_strings_and_arrays() {
        assert_eq!(
            plan_markdown(&json!({"plan": "línea 1\nlínea 2"})).as_deref(),
            Some("línea 1\nlínea 2")
        );
        assert_eq!(
            plan_markdown(&json!({"plan": ["uno", {"step": "dos"}]})).as_deref(),
            Some("uno\ndos")
        );
        assert_eq!(plan_markdown(&json!({})), None);
    }

    #[test]
    fn plans_are_versioned_in_order() {
        let messages = vec![
            msg(0, vec![run(PLAN_TOOL, json!({"plan": "v1"}))]),
            msg(1, vec![run(PLAN_TOOL, json!({"plan": "v2"}))]),
        ];
        let index = collect(&messages);
        match index.get(0, 0) {
            Some(ArtifactSpec::Plan { version, .. }) => assert_eq!(*version, 1),
            other => panic!("{other:?}"),
        }
        match index.get(1, 0) {
            Some(ArtifactSpec::Plan { version, .. }) => assert_eq!(*version, 2),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_the_latest_todo_state_is_marked_latest() {
        let messages = vec![
            msg(
                0,
                vec![run(
                    TODO_TOOL,
                    json!({"todos": [{"content": "a", "status": "pending"}]}),
                )],
            ),
            msg(
                1,
                vec![run(
                    TODO_TOOL,
                    json!({"todos": [{"content": "a", "status": "completed"}]}),
                )],
            ),
        ];
        let index = collect(&messages);
        match index.get(0, 0) {
            Some(ArtifactSpec::Todos { latest, .. }) => assert!(!latest),
            other => panic!("{other:?}"),
        }
        match index.get(1, 0) {
            Some(ArtifactSpec::Todos { latest, items }) => {
                assert!(latest);
                assert_eq!(items[0].state, TaskState::Done);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn comment_message_quotes_each_line() {
        let comments = vec![
            PendingComment {
                line: "Paso 1".into(),
                comment: "Mejor usa Rust.".into(),
            },
            PendingComment {
                line: "Paso 2\ncon dos líneas".into(),
                comment: "Quita esto.".into(),
            },
            PendingComment {
                line: "vacío".into(),
                comment: "  ".into(),
            },
        ];
        assert_eq!(
            comments_message(&comments),
            "> Paso 1\nMejor usa Rust.\n\n> Paso 2\n> con dos líneas\nQuita esto."
        );
    }

    #[test]
    fn split_markdown_keeps_list_items_separate() {
        let md = "# Título\n\nPárrafo uno\nsigue.\n\n- uno\n- dos\n\n1. tres";
        assert_eq!(
            split_markdown(md),
            vec![
                "# Título",
                "Párrafo uno\nsigue.",
                "- uno",
                "- dos",
                "1. tres"
            ]
        );
    }

    #[test]
    fn state_key_only_matters_for_block_rows() {
        assert_eq!(state_key(7, &RowKey::Block(2, 3)), Some((7, 2, 3)));
        assert_eq!(state_key(7, &RowKey::Summary), None);
    }

    #[gpui::test]
    fn the_plan_todos_and_summary_cards_render(cx: &mut gpui::TestAppContext) {
        use crate::fake::{FactoryHandle, FakeFactory, Step};
        use crate::hub::ChatHub;
        use agents_driver::{AgentEvent, AgentKind, AgentStatus, PermissionMode, ToolKind};
        use chat_core::{ChatStore, ThreadSpec};
        use gpui::{px, size};
        use std::sync::Arc;

        cx.update(crate::init);
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let factory = FakeFactory::new(|_, _| {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::ToolCall {
                    id: "p".into(),
                    kind: ToolKind::Other("ExitPlanMode".into()),
                    title: "ExitPlanMode".into(),
                    input_json: serde_json::json!({"plan": "# Plan\n\n- revisar\n- editar"}),
                }),
                Step::now(AgentEvent::ToolCall {
                    id: "t".into(),
                    kind: ToolKind::Other("TodoWrite".into()),
                    title: "TodoWrite".into(),
                    input_json: serde_json::json!({"todos": [
                        {"content": "revisar", "status": "completed"},
                        {"content": "editar", "status": "pending"}
                    ]}),
                }),
                Step::now(AgentEvent::ToolCall {
                    id: "c".into(),
                    kind: ToolKind::Command,
                    title: "cargo test".into(),
                    input_json: serde_json::json!({"command": "cargo test"}),
                }),
                Step::now(AgentEvent::ToolResult {
                    id: "c".into(),
                    ok: true,
                    summary: "7 passed; 0 failed".into(),
                }),
                Step::now(AgentEvent::Text {
                    text: "Listo.".into(),
                    delta: false,
                }),
                Step::now(AgentEvent::Status(AgentStatus::Done)),
            ]
        });
        let store = ChatStore::builder()
            .path(dir.path().join("chat.db"))
            .factory(Arc::new(FactoryHandle(factory)))
            .open()
            .unwrap();
        let hub = cx.update(|cx| ChatHub::create(store.clone(), theme::Theme::dark(), cx));
        let mut spec = ThreadSpec::new(project, AgentKind::ClaudeCode);
        spec.permission = PermissionMode::Ask;
        let rec = store.create_thread(spec).unwrap();
        let rt = store.open(rec.id).unwrap();
        rt.send("hazlo", vec![]).unwrap();

        let (view, vcx) =
            cx.add_window_view(move |_, cx| ChatView::loading(hub, theme::Theme::dark(), cx));
        view.update(vcx, |v, cx| v.bind_runtime(rt, cx));
        vcx.simulate_resize(size(px(1000.0), px(800.0)));

        let start = std::time::Instant::now();
        loop {
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
            view.update(vcx, |v, cx| v.sync(cx));
            let ready = view.read_with(vcx, |v, _| {
                let has = |name: &str| {
                    v.rows.iter().any(|r| {
                        matches!(
                            (&r.kind, name),
                            (crate::rows::RowKind::Plan { .. }, "plan")
                                | (crate::rows::RowKind::Todos { .. }, "todos")
                                | (crate::rows::RowKind::TurnSummary { .. }, "summary")
                        )
                    })
                };
                has("plan") && has("todos") && has("summary")
            });
            if ready {
                break;
            }
            assert!(
                start.elapsed() < std::time::Duration::from_secs(10),
                "cards did not render in time"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        for _ in 0..3 {
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }

        let ids: Vec<usize> = view.read_with(vcx, |v, _| {
            v.rows
                .iter()
                .filter_map(|r| match r.kind {
                    crate::rows::RowKind::Plan { .. } => Some(crate::row_view::row_id(&r.key)),
                    crate::rows::RowKind::Todos { .. } => Some(crate::row_view::row_id(&r.key)),
                    _ => None,
                })
                .collect()
        });
        assert_eq!(ids.len(), 2);
        assert!(ui_kit::testing::bounds_of(vcx, &format!("artifact-plan-{}", ids[0])).is_some());
        assert!(ui_kit::testing::bounds_of(vcx, &format!("artifact-todos-{}", ids[1])).is_some());
    }
}
