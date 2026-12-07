//! The "Planes" mode: a picker, the header of the plan (budget, diff) and the board of tasks in
//! four columns (pending / in flight / done / failed), plus the detail of a clicked card.
//!
//! Pure presentation over [`crate::plans`]: it draws what the harness wrote under
//! `<agent-runs>/plans` and emits [`AgentMapEvent`]s for the actions. It never starts, cancels or
//! applies anything itself, and it uses no timers: the record arrives through the model.

use gpui::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement, SharedString, Styled, div,
    prelude::*, px,
};
use theme::{Radius, Rgba, Theme};
use ui_kit::{Button, DitherMeter, Icon, IconButton, ScrollArea, SectionLabel, icon};

use crate::events::AgentMapEvent;
use crate::fmt;
use crate::parts::chip;
use crate::plans::{PlanAttempt, PlanColumn, PlanRecord, PlanStatus, PlanTask, TaskState};
use crate::view::{AgentMapView, INSPECTOR_WIDTH, MapMode, SPLIT_FROM, panel_pad};

fn with_alpha(color: Rgba, a: f32) -> Rgba {
    Rgba { a, ..color }
}

fn plan_color(theme: &Theme, status: PlanStatus) -> Rgba {
    let c = theme.colors;
    match status {
        PlanStatus::Draft | PlanStatus::Cancelled => c.muted,
        PlanStatus::Running => c.accent,
        PlanStatus::Verifying => c.warning,
        PlanStatus::Done => c.success,
        PlanStatus::Failed => c.error,
    }
}

fn task_color(theme: &Theme, state: TaskState) -> Rgba {
    let c = theme.colors;
    match state {
        TaskState::Pending | TaskState::Cancelled => c.muted,
        TaskState::Running => c.accent,
        TaskState::Verifying | TaskState::Retrying => c.warning,
        TaskState::Done => c.success,
        TaskState::Failed | TaskState::Skipped => c.error,
    }
}

/// A small status pill tinted with the status color.
fn status_pill(theme: &Theme, label: impl Into<SharedString>, color: Rgba) -> AnyElement {
    let ty = theme.typography;
    div()
        .flex_none()
        .h(px(20.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .rounded(px(Radius::CHIP))
        .bg(with_alpha(color, 0.16))
        .text_color(color)
        .text_size(px(ty.ui_size_xs))
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
        .into_any_element()
}

fn mono_block(theme: &Theme, id: impl Into<gpui::ElementId>, text: &str) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    ScrollArea::new(id, theme)
        .w_full()
        .max_h(px(140.0))
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(Radius::CONTROL))
        .bg(c.surface_1)
        .font_family(ty.mono_family)
        .text_size(px(ty.ui_size_xs))
        .text_color(c.text)
        .child(div().w_full().child(SharedString::from(text.to_string())))
        .into_any_element()
}

impl AgentMapView {
    /// The whole body of the "Planes" mode.
    pub(crate) fn plans_body(&mut self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let (plans, loaded) = {
            let m = self.model.read(cx);
            (m.plans().clone(), m.plans_loaded())
        };
        if plans.is_empty() {
            let (title, body) = if loaded {
                (
                    "Sin planes todavía",
                    "Un plan reparte tareas entre perfiles y Selachi las ejecuta por dependencias, \
                     con verificación y un único diff al final. Crea uno con \
                     `selachi-agent plan run archivo.toml` o pídeselo al perfil Líder.",
                )
            } else {
                ("Leyendo planes…", "")
            };
            return div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(self.message(Icon::Task, title, body, self.body_width()))
                .into_any_element();
        }

        self.sync_plan_select(&plans, cx);
        let selected_id = self
            .selected_plan
            .clone()
            .filter(|id| plans.iter().any(|p| &p.id == id))
            .or_else(|| plans.first().map(|p| p.id.clone()));
        self.selected_plan = selected_id.clone();
        let Some(plan) = selected_id
            .as_ref()
            .and_then(|id| plans.iter().find(|p| &p.id == id))
            .cloned()
        else {
            return div().into_any_element();
        };
        let task = self
            .selected_task
            .as_ref()
            .and_then(|id| plan.task(id))
            .cloned();

        let picker = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(self.plan_select.clone())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(t.typography.ui_size_xs))
                    .text_color(t.colors.muted)
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(SharedString::from(plan.id.clone())),
            );

        let split = width >= SPLIT_FROM;
        let main_w = if split && task.is_some() {
            (width - INSPECTOR_WIDTH - 12.0).max(0.0)
        } else {
            width
        };
        let view_width = (main_w - 2.0 * panel_pad(main_w)).max(0.0);
        let header = self.plan_header(&plan, view_width, cx);
        let board = self.plan_board(&plan, cx);

        let main = div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(header)
            .child(board);

        let content: AnyElement = match (task, split) {
            (Some(task), true) => div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_row()
                .gap(px(12.0))
                .child(main)
                .child(
                    div()
                        .w(px(INSPECTOR_WIDTH))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .min_h(px(0.0))
                        .rounded(px(Radius::MD))
                        .bg(t.colors.surface_2)
                        .child(self.plan_detail(&plan, &task, cx)),
                )
                .into_any_element(),
            (Some(task), false) => div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .rounded(px(Radius::MD))
                .bg(t.colors.surface_2)
                .child(self.plan_detail(&plan, &task, cx))
                .into_any_element(),
            (None, _) => main.into_any_element(),
        };

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(picker)
            .child(content)
            .into_any_element()
    }

    /// The plan dropdown: its options (newest first) and the current selection.
    fn sync_plan_select(&mut self, plans: &[PlanRecord], cx: &mut Context<Self>) {
        let current = self
            .selected_plan
            .clone()
            .filter(|id| plans.iter().any(|p| &p.id == id))
            .or_else(|| plans.first().map(|p| p.id.clone()))
            .unwrap_or_default();
        self.selected_plan = Some(current.clone());
        let options: Vec<(String, String)> = plans
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    format!("{} · {}", p.title(), p.status.label()),
                )
            })
            .collect();
        let changed = options != self.plan_options;
        if changed {
            self.plan_options = options.clone();
        }
        let theme = self.theme;
        self.plan_select.update(cx, |s, cx| {
            s.set_theme(theme, cx);
            if changed {
                s.set_options(
                    options
                        .iter()
                        .map(|(v, l)| ui_kit::SelectOption::new(v.clone(), l.clone())),
                    cx,
                );
            }
            s.select_value(&current, cx);
        });
    }

    fn plan_header(&mut self, plan: &PlanRecord, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let color = plan_color(&t, plan.status);

        let mut meta = format!(
            "{} · {}",
            fmt::tokens(plan.billable_tokens()),
            plan.budget_tokens
                .map(|b| format!("de {}", fmt::tokens(b)))
                .unwrap_or_else(|| "sin presupuesto".to_string())
        );
        if plan.total_cost_usd() > 0.0 {
            meta.push_str(&format!(" · {}", fmt::cost(plan.total_cost_usd())));
        }
        if let Some(diff) = plan.diff_label() {
            meta.push_str(&format!(" · {diff}"));
        }
        let fraction = plan
            .budget_tokens
            .filter(|b| *b > 0)
            .map(|b| (plan.billable_tokens() as f32 / b as f32).clamp(0.0, 1.0));

        let actions = self.plan_actions(plan, cx);
        div()
            .flex_none()
            .when(width > 0.0, |d| d.w(px(width)))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(10.0))
            .rounded(px(Radius::MD))
            .bg(c.surface_2)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_lg))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child(SharedString::from(plan.title())),
                    )
                    .child(status_pill(&t, plan.status.label(), color))
                    .child(actions),
            )
            .when(!plan.goal.trim().is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(SharedString::from(plan.goal.clone())),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(DitherMeter::new(&t).segments(8).value(fraction))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(SharedString::from(meta)),
                    ),
            )
            .when_some(plan.reason.clone(), |d, reason| {
                d.child(
                    div()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.error)
                        .child(SharedString::from(reason)),
                )
            })
            .into_any_element()
    }

    /// Start / cancel / apply / open folder, only the ones the plan's status allows.
    fn plan_actions(&mut self, plan: &PlanRecord, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let this = cx.entity();
        let id = plan.id.clone();
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap(px(4.0));

        if plan.status == PlanStatus::Draft {
            let this = this.clone();
            let id = id.clone();
            row = row.child(
                Button::primary("agentmap-plan-start", &t, "Iniciar").on_click(move |_, _, cx| {
                    let ev = AgentMapEvent::StartPlan(id.clone());
                    this.update(cx, |v, cx| v.emit_action(ev, cx));
                }),
            );
        }
        if plan.status.is_active() {
            let this = this.clone();
            let id = id.clone();
            row = row.child(
                Button::tonal("agentmap-plan-cancel", &t, "Cancelar").on_click(move |_, _, cx| {
                    let ev = AgentMapEvent::CancelPlan(id.clone());
                    this.update(cx, |v, cx| v.emit_action(ev, cx));
                }),
            );
        }
        if plan.status == PlanStatus::Done {
            let this = this.clone();
            let id = id.clone();
            row = row.child(
                Button::primary("agentmap-plan-apply", &t, "Aplicar").on_click(move |_, _, cx| {
                    let ev = AgentMapEvent::ApplyPlan(id.clone());
                    this.update(cx, |v, cx| v.emit_action(ev, cx));
                }),
            );
        }
        row = row.child(
            Button::ghost("agentmap-plan-folder", &t, "Carpeta")
                .icon(Icon::FolderOpen)
                .on_click(move |_, _, cx| {
                    let ev = AgentMapEvent::OpenPlanFolder(id.clone());
                    this.update(cx, |v, cx| v.emit_action(ev, cx));
                }),
        );
        row.into_any_element()
    }

    fn plan_board(&mut self, plan: &PlanRecord, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let columns = plan.columns();
        let mut board = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_start()
            .gap(px(8.0))
            .w_full();
        for (ix, column) in PlanColumn::ALL.iter().enumerate() {
            let indices = &columns[ix];
            let mut col = div()
                .flex_1()
                .min_w(px(170.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(6.0))
                .rounded(px(Radius::MD))
                .bg(c.surface_1);
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .px(px(2.0))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_xs))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.muted)
                            .child(column.label()),
                    )
                    .child(
                        div()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(SharedString::from(indices.len().to_string())),
                    ),
            );
            if indices.is_empty() {
                col = col.child(
                    div()
                        .px(px(4.0))
                        .py(px(2.0))
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child("—"),
                );
            }
            for &i in indices {
                col = col.child(self.plan_card(plan, &plan.tasks[i], cx));
            }
            board = board.child(col);
        }
        div()
            .id("agentmap-plan-board")
            .debug_selector(|| "agentmap-plan-board".to_string())
            .flex_1()
            .min_h(px(0.0))
            .child(
                ScrollArea::new("agentmap-plan-board-scroll", &t)
                    .flex_1()
                    .min_h(px(0.0))
                    .fade_edges(true)
                    .track_scroll(self.plan_scroll.clone())
                    .child(board),
            )
            .into_any_element()
    }

    fn plan_card(
        &mut self,
        plan: &PlanRecord,
        task: &PlanTask,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let color = task_color(&t, task.state);
        let selected = self.selected_task.as_deref() == Some(task.id.as_str());
        let this = cx.entity();
        let click = task.id.clone();

        let attempts = task.attempts.len();
        let total = plan
            .max_retries
            .map(|r| (r as usize) + 1)
            .filter(|m| *m > attempts)
            .unwrap_or(attempts);
        let attempt_label = if attempts == 0 {
            "sin intentos".to_string()
        } else {
            format!("intento {attempts}/{total}")
        };
        let tokens = task.tokens();
        let waiting = plan.waiting_on(task);
        let last = task.attempts.last();
        let checks = last.map(|a| a.checks.as_slice()).unwrap_or(&[]);
        let violations = last.map(|a| a.scope_violations.as_slice()).unwrap_or(&[]);

        let mut card = div()
            .id(SharedString::from(format!(
                "plan-card-{}-{}",
                plan.id, task.id
            )))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .p(px(8.0))
            .rounded(px(Radius::SM))
            .bg(if selected { c.surface_3 } else { c.surface_2 })
            .on_click(move |_, _, cx| {
                let id = click.clone();
                this.update(cx, |v, cx| {
                    v.selected_task = Some(id);
                    v.plan_detail_scroll
                        .set_offset(gpui::point(px(0.0), px(0.0)));
                    cx.notify();
                });
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_sm))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child(SharedString::from(task.id.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(color)
                            .child(task.state.label()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(chip(&t, task.profile.clone()))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(SharedString::from(task.agent_model())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.0))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(SharedString::from(attempt_label))
                    .when(tokens > 0, |d| {
                        d.child(SharedString::from(fmt::tokens(tokens)))
                    }),
            );

        if !checks.is_empty() {
            let mut row = div()
                .flex()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(3.0));
            for check in checks {
                let (glyph, color) = if check.ok {
                    (Icon::Check, c.success)
                } else {
                    (Icon::Close, c.error)
                };
                row = row.child(icon(glyph, 12.0, color));
            }
            card = card.child(row);
        }
        if !violations.is_empty() {
            card = card.child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.error)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(SharedString::from(format!(
                        "fuera de alcance: {}",
                        violations.join(", ")
                    ))),
            );
        }
        if !waiting.is_empty() {
            card = card.child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(SharedString::from(format!(
                        "espera a: {}",
                        waiting.join(", ")
                    ))),
            );
        }
        if let Some(reason) = task.reason.clone().filter(|r| !r.trim().is_empty()) {
            card = card.child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.error)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(SharedString::from(reason)),
            );
        }
        card.into_any_element()
    }

    fn plan_detail(
        &mut self,
        plan: &PlanRecord,
        task: &PlanTask,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let color = task_color(&t, task.state);

        let this = cx.entity();
        let close = IconButton::new("agentmap-plan-detail-close", &t, Icon::Close)
            .tooltip("Cerrar el detalle")
            .on_click(move |_, _, cx| {
                this.update(cx, |v, cx| {
                    v.selected_task = None;
                    cx.notify();
                });
            });

        let mut body = div().flex().flex_col().gap(px(10.0)).p(px(10.0));
        body = body
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_lg))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child(SharedString::from(task.id.clone())),
                    )
                    .child(status_pill(&t, task.state.label(), color))
                    .child(close),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(chip(&t, task.profile.clone()))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(SharedString::from(task.agent_model())),
                    ),
            )
            .child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.text)
                    .child(SharedString::from(task.goal.clone())),
            );

        if let Some(summary) = task.summary.clone().filter(|s| !s.trim().is_empty()) {
            body = body.child(SectionLabel::new(&t, "Resumen")).child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.text)
                    .child(SharedString::from(summary)),
            );
        }

        body = body.child(SectionLabel::new(&t, "Intentos"));
        if task.attempts.is_empty() {
            body = body.child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child("Sin intentos todavía."),
            );
        }
        for (ix, attempt) in task.attempts.iter().enumerate() {
            body = body.child(self.plan_attempt(plan, attempt, ix, cx));
        }

        if !task.lessons.is_empty() {
            body = body.child(SectionLabel::new(&t, "Lecciones"));
            let mut list = div().flex().flex_col().gap(px(3.0));
            for lesson in &task.lessons {
                list = list.child(
                    div()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.text)
                        .child(SharedString::from(format!("• {lesson}"))),
                );
            }
            body = body.child(list);
            let this = cx.entity();
            let plan_id = plan.id.clone();
            let task_id = task.id.clone();
            body = body.child(
                Button::tonal("agentmap-plan-accept-lessons", &t, "Aceptar lecciones")
                    .tooltip("Guarda estas lecciones en la memoria del perfil")
                    .on_click(move |_, _, cx| {
                        let ev = AgentMapEvent::AcceptLessons {
                            plan_id: plan_id.clone(),
                            task_id: task_id.clone(),
                        };
                        this.update(cx, |v, cx| v.emit_action(ev, cx));
                    }),
            );
        }

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .child(
                ScrollArea::new("agentmap-plan-detail", &t)
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .fade_edges(true)
                    .track_scroll(self.plan_detail_scroll.clone())
                    .child(body),
            )
            .into_any_element()
    }

    fn plan_attempt(
        &mut self,
        plan: &PlanRecord,
        attempt: &PlanAttempt,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let status = attempt.status.as_deref().unwrap_or("—");
        let try_color = match status {
            "ok" => c.success,
            "error" | "timeout" => c.error,
            "cancelled" => c.muted,
            _ => c.accent,
        };
        let meta = {
            let mut parts = vec![status.to_string()];
            if attempt.tokens > 0 {
                parts.push(fmt::tokens(attempt.tokens));
            }
            if attempt.cost_usd > 0.0 {
                parts.push(fmt::cost(attempt.cost_usd));
            }
            parts.join(" · ")
        };
        let mut block = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .p(px(8.0))
            .rounded(px(Radius::SM))
            .bg(c.surface_1)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(ty.ui_size_xs))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child(SharedString::from(format!("Intento {}", ix + 1))),
                    )
                    .child(
                        div()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(try_color)
                            .child(SharedString::from(meta)),
                    ),
            );
        if let Some(run_id) = attempt
            .run_id
            .clone()
            .filter(|id| id.trim().parse::<i64>().is_ok())
        {
            let this = cx.entity();
            block = block.child(
                Button::ghost("agentmap-plan-open-run", &t, "Abrir corrida")
                    .icon(Icon::ArrowUpRight)
                    .on_click(move |_, _, cx| {
                        let id = run_id.clone();
                        this.update(cx, |v, cx| v.open_plan_run(&id, cx));
                    }),
            );
        }
        if !attempt.scope_violations.is_empty() {
            block = block.child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.error)
                    .child(SharedString::from(format!(
                        "Fuera de alcance: {}",
                        attempt.scope_violations.join(", ")
                    ))),
            );
        }
        for (cix, check) in attempt.checks.iter().enumerate() {
            let (glyph, color) = if check.ok {
                (Icon::Check, c.success)
            } else {
                (Icon::Close, c.error)
            };
            let detail = {
                let mut parts = Vec::new();
                if let Some(code) = check.exit_code {
                    parts.push(format!("salida {code}"));
                }
                if check.secs > 0.0 {
                    parts.push(format!("{:.1} s", check.secs).replace('.', ","));
                }
                parts.join(" · ")
            };
            block = block.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(icon(glyph, 12.0, color))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.text)
                            .child(SharedString::from(check.cmd.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(SharedString::from(detail)),
                    ),
            );
            if !check.output_tail.trim().is_empty() {
                let id = SharedString::from(format!("plan-out-{}-{}-{}", plan.id, ix, cix));
                block = block.child(mono_block(&t, id, &check.output_tail));
            }
        }
        block.into_any_element()
    }

    /// "Abrir corrida": the existing route that shows a run in the tree's inspector.
    fn open_plan_run(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let Ok(id) = run_id.trim().parse::<i64>() else {
            return;
        };
        self.model
            .update(cx, |m, cx| m.open_run(chat_core::ThreadId(id), cx));
        self.set_mode(MapMode::Tree, cx);
    }
}
