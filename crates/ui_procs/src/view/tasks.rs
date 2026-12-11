//! The "Tareas" tab: the tasks the host feeds, the toggle "Reiniciar al guardar", the problems
//! (errors and warnings found in the output) and the tail of the output with clickable lines.

use gpui::{
    AnyElement, Context, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, px,
};
use tasks_svc::{Problem, Severity};
use theme::{Radius, Theme};
use ui_kit::{Badge, BadgeSize, BadgeTone, Button, ButtonSize, Tooltip};

use super::{
    Keyed, ProcsPanel, SHOWN_LINES, SHOWN_PROBLEMS, TaskRun, TaskStatus, clip, empty_state,
    line_ellipsis, text_ellipsis_box,
};
use crate::fmt::plural;

const RESTART_TIP: &str = "Reinicia la tarea cuando cambia un archivo de su carpeta \
(se ignoran target, node_modules, .git, dist, bin y obj). Sin activar no hay ningún vigilante.";

fn status_badge(theme: &Theme, run: &TaskRun) -> Badge {
    match run.status {
        TaskStatus::Running => Badge::new(theme, "En ejecución")
            .size(BadgeSize::Sm)
            .dot(true),
        TaskStatus::Exited(Some(0)) => Badge::new(theme, "Terminó").size(BadgeSize::Sm),
        TaskStatus::Exited(Some(c)) => Badge::new(theme, format!("Falló ({c})"))
            .size(BadgeSize::Sm)
            .tone(BadgeTone::Error),
        TaskStatus::Exited(None) => Badge::new(theme, "Terminó").size(BadgeSize::Sm),
    }
}

/// `2 errores · 1 advertencia`, or `Sin problemas`.
pub(super) fn counts_text(errors: usize, warnings: usize) -> String {
    match (errors, warnings) {
        (0, 0) => "Sin problemas".to_string(),
        (e, 0) => plural(e, "error", "errores"),
        (0, w) => plural(w, "advertencia", "advertencias"),
        (e, w) => format!(
            "{} · {}",
            plural(e, "error", "errores"),
            plural(w, "advertencia", "advertencias")
        ),
    }
}

impl ProcsPanel {
    pub(super) fn tasks_body(&self, cx: &Context<Self>) -> Vec<Keyed> {
        let theme = self.ctx.theme;
        let model = self.model.read(cx);
        let runs = model.task_runs();
        if runs.is_empty() {
            return vec![(
                "tasks-empty".into(),
                empty_state(
                    &theme,
                    "Sin tareas",
                    "Las tareas que lances aparecerán aquí con sus errores y advertencias.",
                ),
            )];
        }
        let selected = model.selected_task().map(|r| r.key.clone());
        let mut out: Vec<Keyed> = runs
            .iter()
            .map(|r| self.task_row(r, selected.as_deref() == Some(r.key.as_str())))
            .collect();
        if let Some(run) = model.selected_task() {
            self.selected_task_rows(run, &mut out);
        }
        out
    }

    fn task_row(&self, run: &TaskRun, selected: bool) -> Keyed {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let key = run.key.clone();
        let model = self.model.clone();
        let id = format!("task-{}", run.key);
        let row = div()
            .id(ElementId::from(SharedString::from(id.clone())))
            .flex_none()
            .px(px(8.0))
            .py(px(6.0))
            .flex()
            .flex_col()
            .gap(px(3.0))
            .rounded(px(Radius::CONTROL))
            .cursor_pointer()
            .when_selected(selected, c.surface_2)
            .hover(move |s| s.bg(c.surface_2))
            .on_click(move |_, _, cx| model.update(cx, |m, cx| m.select_task(&key, cx)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        text_ellipsis_box()
                            .text_size(px(theme.typography.ui_size_md))
                            .font_weight(FontWeight::MEDIUM)
                            .child(clip(&run.label, 40)),
                    )
                    .child(status_badge(&theme, run)),
            )
            .child(
                line_ellipsis()
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child(counts_text(run.error_count(), run.warning_count())),
            );
        (SharedString::from(id), row.into_any_element())
    }

    fn selected_task_rows(&self, run: &TaskRun, out: &mut Vec<Keyed>) {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let key = run.key.clone();

        // Toggle: "Reiniciar al guardar".
        let on = run.restart_on_save;
        let model = self.model.clone();
        let k = key.clone();
        let toggle = if on {
            Button::primary(format!("restart-{key}"), &theme, "Reiniciar al guardar")
        } else {
            Button::tonal(format!("restart-{key}"), &theme, "Reiniciar al guardar")
        }
        .size(ButtonSize::Sm)
        .tooltip(RESTART_TIP)
        .on_click(move |_, _, cx| model.update(cx, |m, cx| m.set_restart_on_save(&k, !on, cx)));
        out.push((
            format!("task-toggle-{key}").into(),
            div()
                .flex_none()
                .mt(px(8.0))
                .px(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(toggle)
                .child(
                    line_ellipsis()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(if on {
                            "Vigilando la carpeta"
                        } else {
                            "Desactivado"
                        }),
                )
                .into_any_element(),
        ));

        // Problems.
        let problems = run.problems();
        out.push((
            format!("task-counts-{key}").into(),
            div()
                .flex_none()
                .mt(px(6.0))
                .px(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    Badge::new(&theme, plural(run.error_count(), "error", "errores"))
                        .size(BadgeSize::Sm)
                        .tone(if run.error_count() > 0 {
                            BadgeTone::Error
                        } else {
                            BadgeTone::Neutral
                        }),
                )
                .child(
                    Badge::new(
                        &theme,
                        plural(run.warning_count(), "advertencia", "advertencias"),
                    )
                    .size(BadgeSize::Sm)
                    .tone(if run.warning_count() > 0 {
                        BadgeTone::Warning
                    } else {
                        BadgeTone::Neutral
                    }),
                )
                .into_any_element(),
        ));
        for (i, p) in problems.iter().take(SHOWN_PROBLEMS).enumerate() {
            out.push(self.problem_row(&key, i, p));
        }
        let hidden = (run.error_count() + run.warning_count()).saturating_sub(SHOWN_PROBLEMS);
        if hidden > 0 {
            out.push((
                format!("task-more-{key}").into(),
                div()
                    .flex_none()
                    .px(px(8.0))
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child(format!("… y {hidden} más"))
                    .into_any_element(),
            ));
        }

        // Output tail: lines with a match open their file.
        out.push((
            format!("task-out-title-{key}").into(),
            div()
                .flex_none()
                .mt(px(8.0))
                .px(px(8.0))
                .text_size(px(theme.typography.ui_size_sm))
                .font_weight(FontWeight::MEDIUM)
                .child("Salida")
                .into_any_element(),
        ));
        let compact = self.is_compact();
        let mut any = false;
        let first = run.line_count().saturating_sub(SHOWN_LINES);
        for (n, line) in run.tail(SHOWN_LINES).enumerate() {
            any = true;
            let id = format!("out-{key}-{}", first + n);
            let mut el = line_ellipsis()
                .id(ElementId::from(SharedString::from(id.clone())))
                .flex_none()
                .px(px(8.0))
                .font_family(theme.typography.mono_family)
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(c.muted);
            if let Some(idx) = line.problem {
                let model = self.model.clone();
                let k = key.clone();
                el = el
                    .cursor_pointer()
                    .text_color(c.accent)
                    .hover(move |s| s.bg(c.surface_2))
                    .tooltip(Tooltip::text(&theme, "Abrir el archivo en esa línea"))
                    .on_click(move |_, _, cx| {
                        model.update(cx, |m, cx| {
                            m.open_problem(&k, idx, cx);
                        });
                    });
            }
            out.push((
                SharedString::from(id),
                el.child(clip(&line.text, if compact { 26 } else { 60 }))
                    .into_any_element(),
            ));
        }
        if !any {
            out.push((
                format!("task-out-empty-{key}").into(),
                div()
                    .flex_none()
                    .px(px(8.0))
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child("Sin salida todavía")
                    .into_any_element(),
            ));
        }
    }

    fn problem_row(&self, key: &str, idx: usize, p: &Problem) -> Keyed {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.is_compact();
        let id = format!("problem-{key}-{idx}");
        let color = match p.severity {
            Severity::Error => c.error,
            Severity::Warning => c.warning,
        };

        let open = {
            let model = self.model.clone();
            let k = key.to_string();
            div()
                .id(ElementId::from(SharedString::from(format!("{id}-open"))))
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .cursor_pointer()
                .tooltip(Tooltip::text(
                    &theme,
                    format!("{}\nAbrir el archivo en esa línea", p.message),
                ))
                .on_click(move |_, _, cx| {
                    model.update(cx, |m, cx| {
                        m.open_problem(&k, idx, cx);
                    });
                })
                .child(
                    text_ellipsis_box()
                        .text_size(px(theme.typography.ui_size_sm))
                        .text_color(color)
                        .child(clip(&p.location(), if compact { 28 } else { 44 })),
                )
                .child(
                    line_ellipsis()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(clip(&p.message, if compact { 30 } else { 56 })),
                )
        };
        let send = {
            let model = self.model.clone();
            let k = key.to_string();
            Button::ghost(format!("{id}-agent"), &theme, "Mandar al agente")
                .size(ButtonSize::Sm)
                .tooltip("Envía el archivo, el mensaje y la salida de alrededor al chat del agente")
                .on_click(move |_, _, cx| {
                    model.update(cx, |m, cx| m.send_problem_to_agent(&k, idx, cx))
                })
        };
        let row: AnyElement = div()
            .flex_none()
            .px(px(8.0))
            .py(px(3.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .rounded(px(Radius::CONTROL))
            .hover(move |s| s.bg(c.surface_2))
            .child(open)
            .child(send)
            .into_any_element();
        (SharedString::from(id), row)
    }
}

/// `when_selected`: a background only when the row is the selected one.
trait WhenSelected: Styled + Sized {
    fn when_selected(self, selected: bool, bg: gpui::Rgba) -> Self {
        if selected { self.bg(bg) } else { self }
    }
}

impl<T: Styled + Sized> WhenSelected for T {}

#[cfg(test)]
mod tests {
    use super::counts_text;

    #[test]
    fn counts_read_in_spanish() {
        assert_eq!(counts_text(0, 0), "Sin problemas");
        assert_eq!(counts_text(1, 0), "1 error");
        assert_eq!(counts_text(2, 0), "2 errores");
        assert_eq!(counts_text(0, 1), "1 advertencia");
        assert_eq!(counts_text(3, 2), "3 errores · 2 advertencias");
    }
}
