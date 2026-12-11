//! "Preguntas del agente": the card that answers a structured `AskUserQuestion` (Claude Code),
//! one question at a time, like the Claude Code VS Code extension.
//!
//! The tool arrives as an `AgentEvent::ApprovalRequest` whose `detail` is the tool input JSON
//! (`{questions: [{question, header, options: [{label, description}], multiSelect}]}`). The
//! [`Quiz`] is the pure state machine (cursor, highlighted row, answers); [`ChatView`] keeps one
//! [`QuestionCard`] per approval row (focus handle, inline field, submitted summary) and paints
//! it. Answering writes Claude's `updatedInput.answers` (question -> label(s), joined with ", "
//! when `multiSelect`) through [`ThreadRuntime::answer_questions`](chat_core::ThreadRuntime).

use chat_core::ApprovalState;
use gpui::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, Focusable as _, FontWeight, IntoElement,
    KeyDownEvent, MouseButton, ParentElement as _, SharedString, Styled as _, Subscription, Window,
    div, prelude::*, px, relative,
};
use serde_json::{Map, Value};
use theme::{Radius, Theme};
use ui_kit::{Button, GhostButton, Icon, TextField, TextFieldEvent, icon};

use crate::chat_view::ChatView;
use crate::rows::RowKey;

/// The Claude Code tool whose input is the questionnaire.
pub const TOOL: &str = "AskUserQuestion";

/// Whether an approval `tool` is the structured questionnaire (only that one is ours).
pub fn is_question_tool(tool: &str) -> bool {
    tool.eq_ignore_ascii_case(TOOL)
}

// ---------------------------------------------------------------------------------------------
// Model (pure)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QOption {
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QItem {
    pub question: String,
    pub header: String,
    pub options: Vec<QOption>,
    pub multi: bool,
}

/// The tool input: the questions, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionsInput {
    pub questions: Vec<QItem>,
}

impl QuestionsInput {
    /// Parses `{questions: [...]}`; `None` when the JSON is not a questionnaire.
    pub fn parse(v: &Value) -> Option<Self> {
        let items = v.get("questions")?.as_array()?;
        let mut questions = Vec::new();
        for (i, q) in items.iter().enumerate() {
            let question = q.get("question").and_then(Value::as_str)?.trim();
            if question.is_empty() {
                continue;
            }
            let header = q
                .get("header")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("Pregunta {}", i + 1));
            let options = q
                .get("options")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|o| {
                            let label = o.get("label").and_then(Value::as_str)?.trim();
                            if label.is_empty() {
                                return None;
                            }
                            Some(QOption {
                                label: label.to_string(),
                                description: o
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .trim()
                                    .to_string(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let multi = q
                .get("multiSelect")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            questions.push(QItem {
                question: question.to_string(),
                header,
                options,
                multi,
            });
        }
        (!questions.is_empty()).then_some(Self { questions })
    }

    pub fn parse_str(detail: &str) -> Option<Self> {
        Self::parse(&serde_json::from_str(detail).ok()?)
    }
}

/// What the user chose for one question.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QAnswer {
    /// Indices into `QItem::options`, in click order (single: at most one).
    pub selected: Vec<usize>,
    /// "Otra respuesta…": the user's own text (single) or extra answer (multi).
    pub custom: Option<String>,
}

/// The questionnaire state machine: one question at a time, then a summary step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quiz {
    pub input: QuestionsInput,
    /// Index of the current question; `input.questions.len()` is the summary step.
    pub cursor: usize,
    /// Highlighted row: `0..options.len()` are options, `options.len()` is "Otra respuesta…".
    pub hi: usize,
    pub answers: Vec<QAnswer>,
}

/// Where the user is in the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirm {
    /// The "Otra respuesta…" row needs the inline field: focus it.
    NeedsCustom,
    /// The answer was taken and the cursor moved (possibly to the summary).
    Advanced,
    /// The question has no answer yet.
    Unanswered,
}

/// What a key does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Move(i32),
    /// 1-based row: `1..=options.len()` options, `options.len() + 1` the custom row.
    Pick(usize),
    Confirm,
    Back,
    Submit,
    Skip,
    None,
}

impl Quiz {
    pub fn new(input: QuestionsInput) -> Self {
        let answers = vec![QAnswer::default(); input.questions.len()];
        Self {
            input,
            cursor: 0,
            hi: 0,
            answers,
        }
    }

    pub fn len(&self) -> usize {
        self.input.questions.len()
    }

    pub fn is_summary(&self) -> bool {
        self.cursor >= self.len()
    }

    pub fn question(&self) -> Option<&QItem> {
        self.input.questions.get(self.cursor)
    }

    pub fn current(&self) -> Option<&QAnswer> {
        self.answers.get(self.cursor)
    }

    pub fn custom_row(&self) -> usize {
        self.question().map_or(0, |q| q.options.len())
    }

    pub fn is_selected(&self, i: usize) -> bool {
        self.current()
            .is_some_and(|a| a.selected.contains(&i))
    }

    pub fn move_hi(&mut self, delta: i32) {
        let Some(q) = self.question() else { return };
        let rows = q.options.len() + 1;
        let cur = self.hi.min(rows - 1) as i32;
        let next = (cur + delta).rem_euclid(rows as i32);
        self.hi = next as usize;
    }

    /// Selects a row (`hi` included) without moving the cursor.
    pub fn pick(&mut self, ix: usize) {
        let Some(q) = self.question().cloned() else {
            return;
        };
        if ix >= q.options.len() {
            self.hi = q.options.len();
            return;
        }
        self.hi = ix;
        let Some(a) = self.answers.get_mut(self.cursor) else {
            return;
        };
        if q.multi {
            if let Some(pos) = a.selected.iter().position(|x| *x == ix) {
                a.selected.remove(pos);
            } else {
                a.selected.push(ix);
                a.selected.sort_unstable();
            }
        } else {
            a.selected = vec![ix];
            a.custom = None;
        }
    }

    /// 1-based key (`1`..`9`).
    pub fn pick_digit(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        let rows = self.custom_row() + 1;
        if n > rows {
            return;
        }
        self.pick(n - 1);
    }

    pub fn select_custom_row(&mut self) {
        self.hi = self.custom_row();
    }

    pub fn set_custom(&mut self, text: String) {
        let Some(q) = self.input.questions.get(self.cursor).cloned() else {
            return;
        };
        let Some(a) = self.answers.get_mut(self.cursor) else {
            return;
        };
        let text = text.trim().to_string();
        a.custom = (!text.is_empty()).then_some(text);
        if !q.multi {
            a.selected.clear();
        }
    }

    pub fn custom_text(&self) -> String {
        self.current()
            .and_then(|a| a.custom.clone())
            .unwrap_or_default()
    }

    pub fn answered(&self, i: usize) -> bool {
        self.answers
            .get(i)
            .is_some_and(|a| !a.selected.is_empty() || a.custom.is_some())
    }

    pub fn is_complete(&self) -> bool {
        (0..self.len()).all(|i| self.answered(i))
    }

    /// `Enter`: take the highlighted row and move on (or ask for the custom text).
    pub fn confirm(&mut self) -> Confirm {
        if self.is_summary() {
            return Confirm::Advanced;
        }
        let Some(q) = self.question().cloned() else {
            return Confirm::Unanswered;
        };
        if self.hi >= q.options.len() {
            if self.custom_text().is_empty() {
                return Confirm::NeedsCustom;
            }
        } else if !self.is_selected(self.hi) {
            // The highlighted option was not taken yet; taking it again on `Enter` would
            // toggle off a multi-select answer.
            self.pick(self.hi);
        }
        if self.answered(self.cursor) {
            self.next();
            Confirm::Advanced
        } else {
            Confirm::Unanswered
        }
    }

    pub fn next(&mut self) {
        if self.cursor < self.len() {
            self.cursor += 1;
            self.hi = self.first_row_for_cursor();
        }
    }

    /// `Backspace` / `←`: previous question (or the last one from the summary).
    pub fn back(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor -= 1;
        self.hi = self.first_row_for_cursor();
        true
    }

    /// Jumps to a question (`len()` = summary) from the navigation dots.
    pub fn jump(&mut self, i: usize) {
        if i > self.len() {
            return;
        }
        self.cursor = i;
        self.hi = self.first_row_for_cursor();
    }

    /// Starts a question at its first selected option (or the first row).
    fn first_row_for_cursor(&self) -> usize {
        self.current()
            .and_then(|a| a.selected.first().copied())
            .unwrap_or(0)
    }

    pub fn act(&self, key: &str) -> Act {
        match key {
            "up" => Act::Move(-1),
            "down" => Act::Move(1),
            "enter" => {
                if self.is_summary() {
                    Act::Submit
                } else {
                    Act::Confirm
                }
            }
            "backspace" | "left" => Act::Back,
            "escape" => Act::Skip,
            k if k.len() == 1 => match k.as_bytes()[0] {
                b'1'..=b'9' => Act::Pick((k.as_bytes()[0] - b'0') as usize),
                _ => Act::None,
            },
            _ => Act::None,
        }
    }

    /// The answer text of question `i`: labels in order plus the custom text.
    pub fn answer_text(&self, i: usize) -> String {
        let Some(q) = self.input.questions.get(i) else {
            return String::new();
        };
        let Some(a) = self.answers.get(i) else {
            return String::new();
        };
        let mut parts: Vec<String> = a
            .selected
            .iter()
            .filter_map(|ix| q.options.get(*ix).map(|o| o.label.clone()))
            .collect();
        if let Some(c) = &a.custom {
            parts.push(c.clone());
        }
        parts.join(", ")
    }

    /// The Claude `answers` object: question text -> answer text.
    pub fn answer_map(&self) -> Value {
        let mut map = Map::new();
        for (i, q) in self.input.questions.iter().enumerate() {
            let answer = self.answer_text(i);
            if !answer.is_empty() {
                map.insert(q.question.clone(), Value::String(answer));
            }
        }
        Value::Object(map)
    }

    /// `(header, question, answer)` of every question, for the summary step.
    pub fn summary_rows(&self) -> Vec<(String, String, String)> {
        self.input
            .questions
            .iter()
            .enumerate()
            .map(|(i, q)| (q.header.clone(), q.question.clone(), self.answer_text(i)))
            .collect()
    }

    /// What a driver without structured answers receives as a plain user message.
    pub fn formatted_message(&self) -> String {
        let mut out = String::from("Respuestas a tus preguntas:");
        for (i, (_, question, answer)) in self.summary_rows().iter().enumerate() {
            out.push_str(&format!("\n{}. {question}\n   → ", i + 1));
            if answer.is_empty() {
                out.push_str("(sin respuesta)");
            } else {
                out.push_str(answer);
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Card (per approval row): state kept by the view
// ---------------------------------------------------------------------------------------------

/// What the card shows once answered (collapsed in the conversation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Done {
    Answers(Vec<(String, String)>),
    Skipped,
}

pub(crate) struct QuestionCard {
    pub request_id: String,
    pub quiz: Quiz,
    pub focus: FocusHandle,
    pub field: Entity<TextField>,
    pub editing: bool,
    pub done: Option<Done>,
    _sub: Subscription,
}

// ---------------------------------------------------------------------------------------------
// The view glue
// ---------------------------------------------------------------------------------------------

impl ChatView {
    /// The card of a question approval, or `None` for the generic approval rendering.
    pub(crate) fn question_card(
        &mut self,
        key: &RowKey,
        request_id: &str,
        detail: &str,
        state: ApprovalState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.qcards.get(key).and_then(|c| c.done.as_ref()).is_some() {
            return Some(self.question_done_card(key, cx));
        }
        if state != ApprovalState::Pending {
            // Answered before this view saw it (thread reloaded): a neutral line, never the raw
            // questionnaire JSON of the generic approval row.
            let t = self.theme;
            let c = t.colors;
            let ty = t.typography;
            let ok = matches!(
                state,
                ApprovalState::Allowed | ApprovalState::AlwaysAllowed
            );
            return Some(
                div()
                    .w_full()
                    .min_w_0()
                    .h(px(28.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child(icon(
                        if ok { Icon::CheckCircle } else { Icon::Close },
                        15.0,
                        if ok { c.success } else { c.muted },
                    ))
                    .child(SharedString::from(format!(
                        "Preguntas del agente · {}",
                        crate::rows::approval_outcome(state)
                    )))
                    .into_any_element(),
            );
        }
        if !self.qcards.contains_key(key) {
            let input = QuestionsInput::parse_str(detail)?;
            let theme = self.theme;
            // `Enter` inside the custom field advances the card and gives the keyboard focus
            // back to it (a submit event has no window to move the focus with).
            let weak = cx.entity().downgrade();
            let k_enter = key.clone();
            let field = cx.new(move |cx| {
                TextField::new(theme, cx)
                    .bare()
                    .placeholder("Escribe tu respuesta…")
                    .on_key_intercept(move |ev, _, window, app| {
                        if ev.keystroke.key == "enter" {
                            let _ = weak.update(app, |this, cx| {
                                this.question_confirm(&k_enter, window, cx)
                            });
                            true
                        } else {
                            false
                        }
                    })
            });
            let k = key.clone();
            let sub = cx.subscribe(&field, move |this, f, ev: &TextFieldEvent, cx| {
                match ev {
                    TextFieldEvent::Changed => {
                        let text = f.read(cx).text().to_string();
                        if let Some(card) = this.qcards.get_mut(&k) {
                            card.quiz.set_custom(text);
                        }
                    }
                    TextFieldEvent::Submit => {
                        let summary = this
                            .qcards
                            .get(&k)
                            .is_some_and(|c| c.quiz.is_summary());
                        if summary {
                            this.question_submit(&k, cx);
                        } else if matches!(
                            this.question_core_confirm(&k, cx),
                            Confirm::Advanced
                        ) {
                            this.question_after_change(&k, true, cx);
                        }
                    }
                    TextFieldEvent::Cancel => this.question_skip(&k, cx),
                    _ => {}
                }
            });
            let focus = cx.focus_handle().tab_stop(true);
            self.qcards.insert(
                key.clone(),
                QuestionCard {
                    request_id: request_id.to_string(),
                    quiz: Quiz::new(input),
                    focus,
                    field,
                    editing: false,
                    done: None,
                    _sub: sub,
                },
            );
        }
        Some(self.question_pending_card(key, window, cx))
    }

    fn question_pending_card(
        &mut self,
        key: &RowKey,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let Some(card) = self.qcards.get(key) else {
            return div().into_any_element();
        };
        let quiz = card.quiz.clone();
        let focus = card.focus.clone();
        let field = card.field.clone();
        let editing = card.editing;
        let request_id = card.request_id.clone();

        let id = crate::row_view::row_id(key);
        let k_back = key.clone();
        let k_next = key.clone();
        let k_custom = key.clone();
        let k_field_click = key.clone();

        let mut head = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(icon(Icon::Chat, 15.0, c.accent))
            .child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child("Preguntas del agente"),
            )
            .child(div().flex_1());
        if !quiz.is_summary() {
            head = head
                .child(
                    div()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(SharedString::from(format!(
                            "Pregunta {} de {}",
                            quiz.cursor + 1,
                            quiz.len()
                        ))),
                )
                .child(self.question_dots(&quiz, key, cx));
        } else {
            head = head.child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child("Revisar respuestas"),
            );
        }

        let body = if quiz.is_summary() {
            self.question_summary(&quiz, key, cx)
        } else {
            let q = quiz.input.questions[quiz.cursor].clone();
            let mut block = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .px(px(7.0))
                                .h(px(19.0))
                                .flex()
                                .items_center()
                                .rounded(px(Radius::PILL))
                                .bg(c.surface_3)
                                .text_size(px(ty.ui_size_xs))
                                .text_color(c.muted)
                                .child(SharedString::from(q.header.clone())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(ty.ui_size_body))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c.text)
                                .debug_selector({
                                    let probe = format!(
                                        "ask-q-{request_id}-{}",
                                        quiz.cursor
                                    );
                                    move || probe
                                })
                                .child(SharedString::from(q.question.to_string())),
                        ),
                );
            for (i, opt) in q.options.iter().enumerate() {
                let selected = quiz.is_selected(i);
                let hot = quiz.hi == i;
                let k = key.clone();
                block = block.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .p(px(9.0))
                        .rounded(px(Radius::SM))
                        .bg(c.surface_1)
                        .when(selected || hot, |d| d.bg(c.surface_2))
                        .when(hot, |d| d.border_1().border_color(c.outline_soft))
                        .cursor_pointer()
                        .id(("ask-opt", id ^ i))
                        .debug_selector({
                            let probe = format!("ask-opt-{request_id}-{i}");
                            move || probe
                        })
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(9.0))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            if let Some(card) = this.qcards.get(&k) {
                                window.focus(&card.focus);
                            }
                            this.question_pick(&k, i, window, cx)
                        }))
                        .child(marker(&t, selected, q.multi))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(ty.ui_size_md))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(c.text)
                                        .child(SharedString::from(opt.label.clone())),
                                )
                                .when(!opt.description.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_size(px(ty.ui_size_sm))
                                            .line_height(relative(1.4))
                                            .text_color(c.muted)
                                            .child(SharedString::from(opt.description.clone())),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(ty.ui_size_xs))
                                .text_color(c.muted)
                                .child(SharedString::from((i + 1).to_string())),
                        ),
                );
            }
            // "Otra respuesta…": the row opens the inline field.
            let custom = quiz.custom_text();
            let custom_hot = quiz.hi == q.options.len();
            block = block.child(
                div()
                    .w_full()
                    .min_w_0()
                    .p(px(9.0))
                    .rounded(px(Radius::SM))
                    .bg(c.surface_1)
                    .when(editing || custom_hot, |d| d.bg(c.surface_2))
                    .when(custom_hot, |d| d.border_1().border_color(c.outline_soft))
                    .cursor_pointer()
                    .id(("ask-custom", id))
                    .debug_selector({
                        let probe = format!("ask-custom-{request_id}");
                        move || probe
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if let Some(card) = this.qcards.get(&k_custom) {
                            window.focus(&card.focus);
                        }
                        this.question_custom(&k_custom, window, cx)
                    }))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(9.0))
                    .child(marker(&t, editing, false))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(ty.ui_size_md))
                            .text_color(if editing { c.text } else { c.muted })
                            .child(SharedString::from(if custom.is_empty() {
                                "Otra respuesta…".to_string()
                            } else {
                                custom
                            })),
                    ),
            );
            if editing {
                block = block.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(Radius::SM))
                        .bg(c.surface_2)
                        .border_1()
                        .border_color(c.outline_soft)
                        .id(("ask-field", id))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, _cx| {
                                if let Some(card) = this.qcards.get(&k_field_click) {
                                    window.focus(&card.focus);
                                }
                            }),
                        )
                        .child(field),
                );
            }
            block.into_any_element()
        };

        let dots = div().flex_1();
        let back = GhostButton::new(format!("ask-back-{id}"), &t, "Atrás")
            .disabled(quiz.cursor == 0)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.question_back(&k_back, window, cx)
            }));
        let next_label = if quiz.is_summary() {
            "Enviar"
        } else if quiz.cursor + 1 == quiz.len() {
            "Revisar"
        } else {
            "Siguiente"
        };
        let primary: AnyElement = if quiz.is_summary() {
            Button::primary(format!("ask-send-{id}"), &t, next_label)
                .icon(Icon::Send)
                .disabled(!quiz.is_complete())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.question_submit(&k_next, cx)
                }))
                .into_any_element()
        } else {
            Button::action(format!("ask-next-{id}"), &t, next_label)
                .icon(Icon::ChevronRight)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.question_next(&k_next, window, cx)
                }))
                .into_any_element()
        };

        let footer = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(back)
            .child(dots)
            .child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child("Esc: omitir · ↑↓: mover · 1-9: elegir"),
            )
            .child(primary);

        let k_esc = key.clone();
        let k_focus = key.clone();
        div()
            .w_full()
            .min_w_0()
            .my(px(8.0))
            .p(px(14.0))
            .rounded(px(Radius::MD))
            .bg(c.surface_1)
            .border_1()
            .border_color(c.outline_soft)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .id(("ask-card", id))
            .debug_selector({
                let probe = format!("ask-card-{request_id}");
                move || probe
            })
            .track_focus(&focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, _cx| {
                    if let Some(card) = this.qcards.get(&k_focus) {
                        window.focus(&card.focus);
                    }
                }),
            )
            .on_key_down(cx.listener(
                move |this, ev: &KeyDownEvent, window, cx| {
                    this.question_key(&k_esc, ev, window, cx)
                },
            ))
            .child(head)
            .child(body)
            .child(footer)
            .into_any_element()
    }

    /// Compact, read-only "Respuestas" summary left in the conversation.
    fn question_done_card(&self, key: &RowKey, _cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let Some(card) = self.qcards.get(key) else {
            return div().into_any_element();
        };
        let Some(done) = &card.done else {
            return div().into_any_element();
        };
        let id = crate::row_view::row_id(key);
        let mut lines = div().w_full().min_w_0().flex().flex_col().gap(px(5.0));
        match done {
            Done::Skipped => {
                lines = lines.child(
                    div()
                        .text_size(px(ty.ui_size_md))
                        .text_color(c.muted)
                        .child("Omitido"),
                );
            }
            Done::Answers(rows) => {
                for (header, answer) in rows {
                    lines = lines.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_start()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(6.0))
                                    .h(px(18.0))
                                    .flex()
                                    .items_center()
                                    .rounded(px(Radius::PILL))
                                    .bg(c.surface_3)
                                    .text_size(px(ty.ui_size_xs))
                                    .text_color(c.muted)
                                    .child(SharedString::from(header.clone())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(ty.ui_size_sm))
                                    .text_color(c.text)
                                    .child(SharedString::from(answer.clone())),
                            ),
                    );
                }
            }
        }
        div()
            .w_full()
            .min_w_0()
            .my(px(6.0))
            .p(px(10.0))
            .rounded(px(Radius::MD))
            .bg(c.surface_1)
            .border_1()
            .border_color(c.outline_soft)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .id(("ask-done", id))
            .debug_selector({
                let probe = format!("ask-done-{}", card.request_id);
                move || probe
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(
                        if matches!(done, Done::Skipped) {
                            Icon::Close
                        } else {
                            Icon::CheckCircle
                        },
                        14.0,
                        if matches!(done, Done::Skipped) {
                            c.muted
                        } else {
                            c.success
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_sm))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child("Respuestas"),
                    ),
            )
            .child(lines)
            .into_any_element()
    }

    fn question_dots(
        &self,
        quiz: &Quiz,
        key: &RowKey,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = self.theme.colors;
        let id = crate::row_view::row_id(key);
        let k = key.clone();
        let mut row = div().flex().flex_row().items_center().gap(px(4.0));
        for i in 0..quiz.len() {
            let k = k.clone();
            let answered = quiz.answered(i);
            let current = quiz.cursor == i;
            row = row.child(
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded(px(Radius::PILL))
                    .when(answered, |d| d.bg(c.accent_strong))
                    .when(!answered, |d| d.bg(c.surface_4))
                    .when(current, |d| d.border_1().border_color(c.accent))
                    .cursor_pointer()
                    .id(("ask-dot", id ^ i))
                    .debug_selector({
                        let probe = format!("ask-dot-{}", i);
                        move || probe
                    })
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            if let Some(card) = this.qcards.get(&k) {
                                window.focus(&card.focus);
                            }
                            this.question_jump(&k, i, window, cx)
                        },
                    )),
            );
        }
        row
    }

    fn question_summary(&self, quiz: &Quiz, key: &RowKey, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let id = crate::row_view::row_id(key);
        let mut col = div().w_full().min_w_0().flex().flex_col().gap(px(8.0));
        for (i, (header, question, answer)) in quiz.summary_rows().iter().enumerate() {
            let k = key.clone();
            col = col.child(
                div()
                    .w_full()
                    .min_w_0()
                    .p(px(9.0))
                    .rounded(px(Radius::SM))
                    .bg(c.surface_1)
                    .cursor_pointer()
                    .id(("ask-sum", id ^ i))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if let Some(card) = this.qcards.get(&k) {
                            window.focus(&card.focus);
                        }
                        this.question_jump(&k, i, window, cx)
                    }))
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .px(px(6.0))
                                    .h(px(18.0))
                                    .flex()
                                    .items_center()
                                    .rounded(px(Radius::PILL))
                                    .bg(c.surface_3)
                                    .text_size(px(ty.ui_size_xs))
                                    .text_color(c.muted)
                                    .child(SharedString::from(header.clone())),
                            )
                            .child(icon(Icon::Edit, 12.0, c.muted)),
                    )
                    .child(
                        div()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child(SharedString::from(question.clone())),
                    )
                    .child(
                        div()
                            .text_size(px(ty.ui_size_md))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child(SharedString::from(if answer.is_empty() {
                                "Sin responder".to_string()
                            } else {
                                answer.clone()
                            })),
                    ),
            );
        }
        col.into_any_element()
    }

    // ----- actions -------------------------------------------------------------------------

    pub(crate) fn question_pick(
        &mut self,
        key: &RowKey,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut advanced = false;
        if let Some(card) = self.qcards.get_mut(key) {
            if card.done.is_some() {
                return;
            }
            card.editing = false;
            card.quiz.pick(ix);
            if !card.quiz.input.questions[card.quiz.cursor].multi && card.quiz.current().is_some() {
                card.quiz.next();
                advanced = true;
            }
        }
        let _ = window;
        self.question_after_change(key, advanced, cx);
    }

    pub(crate) fn question_custom(
        &mut self,
        key: &RowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(card) = self.qcards.get_mut(key) {
            if card.done.is_some() {
                return;
            }
            card.quiz.select_custom_row();
            card.editing = true;
            let text = card.quiz.custom_text();
            let field = card.field.clone();
            if field.read(cx).text() != text {
                field.update(cx, |f, cx| f.set_text(&text, cx));
            }
            window.focus(&field.read(cx).focus_handle(cx));
        }
        self.question_after_change(key, false, cx);
    }

    pub(crate) fn question_key(
        &mut self,
        key: &RowKey,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(card) = self.qcards.get(key) else {
            return;
        };
        if card.done.is_some() {
            return;
        }
        let field_focused = card.editing
            && card
                .field
                .read(cx)
                .focus_handle(cx)
                .is_focused(window);
        if field_focused && ev.keystroke.key != "escape" {
            return;
        }
        let act = card.quiz.act(&ev.keystroke.key);
        self.question_apply(key, act, window, cx);
    }

    fn question_apply(
        &mut self,
        key: &RowKey,
        act: Act,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match act {
            Act::Skip => self.question_skip(key, cx),
            Act::Submit => self.question_submit(key, cx),
            Act::Back => self.question_back(key, window, cx),
            Act::Move(delta) => {
                if let Some(card) = self.qcards.get_mut(key) {
                    card.quiz.move_hi(delta);
                    card.editing = false;
                }
                self.question_after_change(key, false, cx);
            }
            Act::Pick(n) => {
                let mut custom = None;
                let mut advanced = false;
                if let Some(card) = self.qcards.get_mut(key) {
                    let before = card.quiz.cursor;
                    card.quiz.pick_digit(n);
                    if card.quiz.hi == card.quiz.custom_row() {
                        custom = Some(());
                    } else if !card.quiz.input.questions[before].multi {
                        card.quiz.next();
                        advanced = true;
                    }
                }
                if custom.is_some() {
                    self.question_custom(key, window, cx);
                } else {
                    self.question_after_change(key, advanced, cx);
                }
            }
            Act::Confirm => self.question_confirm(key, window, cx),
            Act::None => {}
        }
    }

    /// The state-machine half of `Enter` (also the inline field's Submit).
    fn question_core_confirm(&mut self, key: &RowKey, _cx: &mut Context<Self>) -> Confirm {
        let Some(card) = self.qcards.get_mut(key) else {
            return Confirm::Unanswered;
        };
        if card.done.is_some() {
            return Confirm::Unanswered;
        }
        let res = card.quiz.confirm();
        match res {
            Confirm::NeedsCustom => card.editing = true,
            Confirm::Advanced => card.editing = false,
            Confirm::Unanswered => card.editing = false,
        }
        res
    }

    /// `Enter`: take the highlighted answer and advance (or focus the custom field).
    pub(crate) fn question_confirm(
        &mut self,
        key: &RowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let summary = self
            .qcards
            .get(key)
            .is_some_and(|c| c.done.is_none() && c.quiz.is_summary());
        if summary {
            self.question_submit(key, cx);
            return;
        }
        match self.question_core_confirm(key, cx) {
            Confirm::NeedsCustom => {
                self.question_focus_field(key, cx);
                if let Some(card) = self.qcards.get(key) {
                    let focus = card.field.read(cx).focus_handle(cx);
                    window.focus(&focus);
                }
                self.refresh_question_row(key, cx);
            }
            Confirm::Advanced => {
                self.question_after_change(key, true, cx);
                if let Some(card) = self.qcards.get(key) {
                    window.focus(&card.focus);
                }
            }
            Confirm::Unanswered => {
                self.refresh_question_row(key, cx);
                if let Some(card) = self.qcards.get(key) {
                    window.focus(&card.focus);
                }
            }
        }
    }

    fn question_focus_field(&mut self, key: &RowKey, cx: &mut Context<Self>) {
        let Some(card) = self.qcards.get_mut(key) else {
            return;
        };
        let text = card.quiz.custom_text();
        let field = card.field.clone();
        if field.read(cx).text() != text {
            field.update(cx, |f, cx| f.set_text(&text, cx));
        }
    }

    pub(crate) fn question_next(
        &mut self,
        key: &RowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.question_confirm(key, window, cx);
        // A click on the button moved the keyboard focus to it: give it back to the card so the
        // number/arrow shortcuts keep working.
        if let Some(card) = self.qcards.get(key)
            && !card.editing
        {
            window.focus(&card.focus);
        }
    }

    pub(crate) fn question_back(
        &mut self,
        key: &RowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(card) = self.qcards.get_mut(key) {
            if card.done.is_some() {
                return;
            }
            card.editing = false;
            card.quiz.back();
        }
        self.question_after_change(key, false, cx);
        if let Some(card) = self.qcards.get(key) {
            window.focus(&card.focus);
        }
    }

    pub(crate) fn question_jump(
        &mut self,
        key: &RowKey,
        i: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(card) = self.qcards.get_mut(key) {
            if card.done.is_some() {
                return;
            }
            card.editing = false;
            card.quiz.jump(i);
        }
        self.question_after_change(key, false, cx);
    }

    /// Esc / "Omitir": cancels the tool call (Claude's deny) and leaves a compact "Omitido".
    pub(crate) fn question_skip(&mut self, key: &RowKey, cx: &mut Context<Self>) {
        let request_id = {
            let Some(card) = self.qcards.get_mut(key) else {
                return;
            };
            if card.done.is_some() {
                return;
            }
            card.done = Some(Done::Skipped);
            card.request_id.clone()
        };
        if let Some(rt) = self.runtime.clone()
            && let Err(e) = rt.approve(&request_id, chat_core::ApprovalDecision::Deny)
        {
            self.set_notice(format!("No se pudo omitir la pregunta: {e}"), cx);
        }
        self.refresh_question_row(key, cx);
    }

    pub(crate) fn question_submit(&mut self, key: &RowKey, cx: &mut Context<Self>) {
        let (request_id, answers, rows, formatted) = {
            let Some(card) = self.qcards.get(key) else {
                return;
            };
            if card.done.is_some() {
                return;
            }
            if !card.quiz.is_complete() {
                self.set_notice("Responde todas las preguntas antes de enviar", cx);
                return;
            }
            let rows: Vec<(String, String)> = card
                .quiz
                .summary_rows()
                .into_iter()
                .map(|(header, _, answer)| (header, answer))
                .collect();
            (
                card.request_id.clone(),
                card.quiz.answer_map(),
                rows,
                card.quiz.formatted_message(),
            )
        };
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        let claude = self
            .record
            .as_ref()
            .is_some_and(|r| r.agent == agents_driver::AgentKind::ClaudeCode);
        if claude {
            if let Err(e) = rt.answer_questions(&request_id, &answers) {
                // The approval vanished (expired, answered elsewhere): tell the user.
                self.set_notice(format!("No se pudo enviar las respuestas: {e}"), cx);
                return;
            }
        } else {
            // Outside Claude the question tool has no answer channel: the answers go as text,
            // and the permission is allowed so the turn can continue.
            let _ = rt.approve(&request_id, chat_core::ApprovalDecision::Allow);
            if let Err(e) = rt.send(formatted, vec![]) {
                self.set_notice(format!("No se pudo enviar las respuestas: {e}"), cx);
                return;
            }
        }
        if let Some(card) = self.qcards.get_mut(key) {
            card.done = Some(Done::Answers(rows));
        }
        self.refresh_question_row(key, cx);
    }

    fn question_after_change(&mut self, key: &RowKey, advanced: bool, cx: &mut Context<Self>) {
        if advanced {
            // Bring the inline field's text in step with the new question.
            let text = self
                .qcards
                .get(key)
                .and_then(|c| c.quiz.current())
                .and_then(|a| a.custom.clone())
                .unwrap_or_default();
            if let Some(card) = self.qcards.get(key) {
                let field = card.field.clone();
                if field.read(cx).text() != text {
                    field.update(cx, |f, cx| f.set_text(&text, cx));
                }
            }
        }
        self.refresh_question_row(key, cx);
    }

    fn refresh_question_row(&mut self, key: &RowKey, cx: &mut Context<Self>) {
        self.refresh_row(key, cx);
    }

    // ----- test probes -----------------------------------------------------------------------

    #[cfg(test)]
    pub(crate) fn question_cursor(&self, key: &RowKey) -> Option<usize> {
        self.qcards.get(key).map(|c| c.quiz.cursor)
    }

}

/// Radio (single) / checkbox (multi) marker, drawn with tokens (no new SVG).
fn marker(t: &Theme, on: bool, multi: bool) -> gpui::Div {
    let c = t.colors;
    let outer = div()
        .flex_none()
        .w(px(16.0))
        .h(px(16.0))
        .mt(px(1.0))
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(if on { c.accent_strong } else { c.outline })
        .bg(if on { c.accent_strong } else { c.surface_1 });
    let outer = if multi {
        outer.rounded(px(Radius::XS))
    } else {
        outer.rounded(px(Radius::PILL))
    };
    outer.when(on, |d| {
        d.child(
            div()
                .w(px(if multi { 9.0 } else { 7.0 }))
                .h(px(if multi { 9.0 } else { 7.0 }))
                .rounded(px(if multi { Radius::XS } else { Radius::PILL }))
                .bg(c.on_accent_strong),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input() -> QuestionsInput {
        QuestionsInput::parse(&json!({
            "questions": [
                {
                    "question": "¿Qué framework usamos?",
                    "header": "Framework",
                    "options": [
                        {"label": "React", "description": "Componentes"},
                        {"label": "Vue", "description": "Progresivo"},
                        {"label": "Svelte", "description": "Compilado"}
                    ],
                    "multiSelect": false
                },
                {
                    "question": "¿Qué tests?",
                    "header": "Tests",
                    "options": [
                        {"label": "Unitarios", "description": ""},
                        {"label": "E2E", "description": ""}
                    ],
                    "multiSelect": true
                }
            ]
        }))
        .expect("questionnaire")
    }

    #[test]
    fn parses_single_and_multiselect_questions() {
        let q = input();
        assert_eq!(q.questions.len(), 2);
        assert_eq!(q.questions[0].header, "Framework");
        assert_eq!(q.questions[0].options.len(), 3);
        assert!(!q.questions[0].multi);
        assert!(q.questions[1].multi);
        assert_eq!(q.questions[1].options[1].label, "E2E");
    }

    #[test]
    fn rejects_json_without_questions() {
        assert!(QuestionsInput::parse(&json!({"tool": "x"})).is_none());
        assert!(QuestionsInput::parse(&json!({"questions": []})).is_none());
        assert!(QuestionsInput::parse_str("no es json").is_none());
    }

    #[test]
    fn single_select_advances_and_back_returns() {
        let mut z = Quiz::new(input());
        assert_eq!(z.cursor, 0);
        z.pick_digit(2);
        assert_eq!(z.answer_text(0), "Vue");
        assert!(z.answer_text(0) == "Vue");
        z.next();
        assert_eq!(z.cursor, 1);
        assert!(z.back());
        assert_eq!(z.cursor, 0);
        assert_eq!(z.hi, 1, "back highlights the chosen option");
    }

    #[test]
    fn multi_select_toggles_and_joins_labels() {
        let mut z = Quiz::new(input());
        z.jump(1);
        z.pick_digit(1);
        z.pick_digit(2);
        assert_eq!(z.answer_text(1), "Unitarios, E2E");
        z.pick_digit(1);
        assert_eq!(z.answer_text(1), "E2E");
    }

    #[test]
    fn custom_answer_replaces_the_selection_and_is_used() {
        let mut z = Quiz::new(input());
        z.select_custom_row();
        z.set_custom("  Angular  ".into());
        assert_eq!(z.custom_text(), "Angular");
        assert!(!z.is_selected(0));
        z.next();
        assert_eq!(z.answer_text(0), "Angular");
        let map = z.answer_map();
        assert_eq!(map["¿Qué framework usamos?"], "Angular");
    }

    #[test]
    fn custom_plus_multi_keeps_both() {
        let mut z = Quiz::new(input());
        z.jump(1);
        z.pick_digit(1);
        z.select_custom_row();
        z.set_custom("Integración".into());
        assert_eq!(z.answer_text(1), "Unitarios, Integración");
    }

    #[test]
    fn enter_on_the_custom_row_asks_for_the_text_then_advances() {
        let mut z = Quiz::new(input());
        z.select_custom_row();
        assert_eq!(z.confirm(), Confirm::NeedsCustom);
        z.set_custom("Solid".into());
        assert_eq!(z.confirm(), Confirm::Advanced);
        assert_eq!(z.cursor, 1);
    }

    #[test]
    fn summary_needs_every_question_answered() {
        let mut z = Quiz::new(input());
        z.pick_digit(1);
        z.next();
        assert!(!z.is_complete());
        z.pick_digit(2);
        assert!(z.is_complete());
        z.next();
        assert!(z.is_summary());
        assert_eq!(z.act("enter"), Act::Submit);
        assert_eq!(z.act("escape"), Act::Skip);
        assert_eq!(z.act("3"), Act::Pick(3));
    }

    #[test]
    fn answer_map_and_fallback_message_are_the_driver_contract() {
        let mut z = Quiz::new(input());
        z.pick_digit(1);
        z.next();
        z.pick_digit(1);
        z.pick_digit(2);
        let map = z.answer_map();
        assert_eq!(map["¿Qué framework usamos?"], "React");
        assert_eq!(map["¿Qué tests?"], "Unitarios, E2E");
        let text = z.formatted_message();
        assert!(text.starts_with("Respuestas a tus preguntas:"));
        assert!(text.contains("1. ¿Qué framework usamos?"));
        assert!(text.contains("→ React"));
    }

    #[test]
    fn arrows_wrap_over_options_and_the_custom_row() {
        let mut z = Quiz::new(input());
        assert_eq!(z.hi, 0);
        z.move_hi(-1);
        assert_eq!(z.hi, 3, "custom row of a 3-option question");
        z.move_hi(1);
        assert_eq!(z.hi, 0);
        assert_eq!(z.act("up"), Act::Move(-1));
        assert_eq!(z.act("left"), Act::Back);
        assert_eq!(z.act("a"), Act::None);
    }

    #[test]
    fn full_flow_map_matches_the_claude_payload_shape() {
        let mut z = Quiz::new(input());
        z.pick_digit(3);
        z.next();
        z.pick_digit(1);
        z.pick_digit(2);
        z.next();
        assert!(z.is_complete());
        let map = z.answer_map();
        assert_eq!(
            map,
            json!({
                "¿Qué framework usamos?": "Svelte",
                "¿Qué tests?": "Unitarios, E2E"
            })
        );
    }
}
