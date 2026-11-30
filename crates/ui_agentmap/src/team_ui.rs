//! The inspector of a team (ola 11): the group node shows what each role reported and how the reports
//! were merged; a role that never ran (skipped by `when`, pending, refused) shows why.
//!
//! Like every inspector it runs nothing: «Cancelar equipo» asks inline and emits
//! [`AgentMapEvent::CancelTeam`]; the host writes the team's cancel marker.

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::GhostButton;

use crate::fmt;
use crate::inspector::{button, fact, muted, section};
use crate::parts::{chip, lead_mark, status_color, status_mark};
use crate::teams::{RoleState, TeamEntryInfo, TeamInfo};
use crate::tree::{MapNode, NodeKey};
use crate::view::{AgentMapView, Pending};
use chat_core::ThreadId;

fn report_block(theme: &Theme, id: SharedString, text: &str) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    div()
        .id(id)
        .flex_none()
        .w_full()
        .max_h(px(240.0))
        .overflow_y_scroll()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(Radius::CONTROL))
        .bg(c.surface_1)
        .font_family(ty.mono_family)
        .text_size(px(ty.ui_size_sm))
        .text_color(c.text)
        .child(SharedString::from(text.to_string()))
        .into_any_element()
}

fn tokens_text(used: u64, budget: Option<u64>) -> String {
    match budget {
        Some(b) => format!("{} de {} tokens", fmt::tokens(used), fmt::tokens(b)),
        None => format!("{} tokens", fmt::tokens(used)),
    }
}

impl AgentMapView {
    /// One role of the group: state, who it is, its report and a way to open its run.
    fn team_role_block(
        &self,
        team: &TeamInfo,
        e: &TeamEntryInfo,
        this: &Entity<AgentMapView>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let status = e.state.node_status();
        let mut head = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .when_some(status_mark(&t, status), |d, s| d.child(s))
            .child(
                div()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_md))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child(SharedString::from(e.label.clone())),
            );
        if !e.phase_label().is_empty() {
            head = head.child(chip(&t, e.phase_label()));
        }
        head = head.child(
            div()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_sm))
                .text_color(status_color(&t, status))
                .child(e.state.label()),
        );
        let mut col = div().flex().flex_col().gap(px(6.0)).child(head);
        let mut facts: Vec<String> = Vec::new();
        if let Some(a) = &e.agent {
            facts.push(crate::tree::agent_display(a));
        }
        if e.billable_tokens > 0 || e.budget_tokens.is_some() {
            facts.push(tokens_text(e.billable_tokens, e.budget_tokens));
        }
        if !e.files_changed.is_empty() {
            facts.push(format!("{} archivo(s)", e.files_changed.len()));
        }
        if let (Some(s), Some(f)) = (e.started_ms, e.finished_ms) {
            facts.push(fmt::duration_ms((f - s).max(0)));
        }
        if !facts.is_empty() {
            col = col.child(muted(&t, facts.join(" · ")));
        }
        if let Some(r) = e.reason.as_deref().filter(|_| e.state != RoleState::Done) {
            col = col.child(muted(&t, r.to_string()));
        }
        if let Some(s) = &e.summary {
            col = col.child(report_block(
                &t,
                SharedString::from(format!("team-report-{}-{}", team.team_run_id, e.role)),
                s,
            ));
        }
        if !e.files_changed.is_empty() {
            col = col.child(muted(&t, e.files_changed.join(", ")));
        }
        if let Some(run) = e.run_id.as_deref().and_then(|r| r.parse::<i64>().ok()) {
            let this = this.clone();
            col = col.child(
                GhostButton::new(
                    format!("agentmap-team-open-{run}"),
                    &t,
                    "Abrir la ejecución",
                )
                .on_click(move |_, _, cx| {
                    this.update(cx, |v, cx| {
                        v.select(Some(NodeKey::Thread(ThreadId(run))), cx)
                    })
                }),
            );
        }
        div()
            .p(px(10.0))
            .rounded(px(Radius::CONTROL))
            .bg(c.surface_2)
            .child(col)
            .into_any_element()
    }

    /// The inspector of a team group or of a role without a run.
    pub(crate) fn team_inspector(
        &mut self,
        node: &MapNode,
        top: AnyElement,
        now: i64,
        this: &Entity<AgentMapView>,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let stack = self.facts_stacked();
        let c = t.colors;
        let ty = t.typography;
        let confirm = self.confirm_strip(node, this);

        let (status_text, mode_chip): (String, Option<&'static str>) =
            match (node.team_group(), node.team_role()) {
                (Some(g), _) => (g.status.label().to_string(), Some(g.mode_label())),
                (_, Some(r)) => (r.state.label().to_string(), None),
                _ => (node.status.label().to_string(), None),
            };
        let title = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.0))
                    .child(div().pt(px(2.0)).child(lead_mark(&t, node, 16.0)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(ty.ui_size_lg))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child(SharedString::from(node.title.clone())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .when_some(status_mark(&t, node.status), |d, s| d.child(s))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_md))
                            .text_color(status_color(&t, node.status))
                            .child(SharedString::from(status_text)),
                    )
                    .when_some(node.duration_ms(now), |d, ms| {
                        d.child(
                            div()
                                .whitespace_nowrap()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.muted)
                                .child(SharedString::from(fmt::duration_ms(ms))),
                        )
                    })
                    .when_some(mode_chip, |d, m| d.child(chip(&t, m))),
            );

        let mut body: Vec<AnyElement> = Vec::new();
        if let Some(team) = node.team_group() {
            let mut facts = vec![
                fact(&t, stack, "Equipo", team.team.clone()),
                fact(&t, stack, "Modo", team.mode_label()),
                fact(&t, stack, "Roles", team.entries.len().to_string()),
                fact(
                    &t,
                    stack,
                    "Tokens",
                    tokens_text(team.tokens_used, team.budget_tokens),
                ),
                fact(
                    &t,
                    stack,
                    "Concurrencia",
                    format!("{} a la vez", team.max_concurrent),
                ),
            ];
            if team.cost_usd() > 0.0 {
                facts.push(fact(&t, stack, "Coste", format!("${:.2}", team.cost_usd())));
            }
            if let Some(l) = &team.launcher {
                facts.push(fact(&t, stack, "Lanzado por", l.to_uppercase()));
            }
            body.push(section(&t, "Resumen", facts));
            if !team.task.is_empty() {
                body.push(section(
                    &t,
                    "Tarea enviada a cada rol",
                    vec![report_block(
                        &t,
                        SharedString::from(format!("team-task-{}", team.team_run_id)),
                        &team.task,
                    )],
                ));
            }
            body.push(section(
                &t,
                "Informes por rol",
                team.entries
                    .iter()
                    .map(|e| self.team_role_block(team, e, this))
                    .collect(),
            ));
            if let Some(s) = &team.synthesis {
                let who = if s.by == "orchestrator" {
                    "Síntesis · la hace el orquestador".to_string()
                } else {
                    let label = team
                        .entries
                        .iter()
                        .find(|e| e.role == s.by)
                        .map(|e| e.label.clone())
                        .unwrap_or_else(|| s.by.clone());
                    format!("Síntesis · {label}")
                };
                let inner: Vec<AnyElement> = match (&s.report, &s.prompt) {
                    (Some(r), _) => vec![report_block(
                        &t,
                        SharedString::from(format!("team-synth-{}", team.team_run_id)),
                        r,
                    )],
                    (None, Some(p)) => vec![
                        muted(
                            &t,
                            "El orquestador que lanzó el equipo junta los informes; esto es lo que se le pidió.",
                        ),
                        report_block(
                            &t,
                            SharedString::from(format!("team-synth-{}", team.team_run_id)),
                            p,
                        ),
                    ],
                    (None, None) => vec![muted(&t, "Aún sin síntesis.")],
                };
                body.push(section(&t, &who, inner));
            }
            if !team.notes.is_empty() {
                body.push(section(
                    &t,
                    "Notas",
                    team.notes
                        .iter()
                        .map(|n| muted(&t, format!("· {n}")))
                        .collect(),
                ));
            }
            if team.is_active() {
                let key = node.key.clone();
                body.push(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(button(
                            this,
                            &t,
                            "agentmap-act-cancel-team",
                            "Cancelar equipo",
                            false,
                            Box::new(move |v, cx| {
                                v.pending = Some(Pending::Cancel(key.clone()));
                                cx.notify();
                            }),
                        ))
                        .into_any_element(),
                );
            }
        } else if let Some(r) = node.team_role() {
            let mut facts = vec![
                fact(&t, stack, "Rol", r.label.clone()),
                fact(&t, stack, "Estado", r.state.label()),
            ];
            if !r.phase_label().is_empty() {
                facts.push(fact(&t, stack, "Fase", r.phase_label()));
            }
            body.push(section(&t, "Resumen", facts));
            body.push(section(
                &t,
                "Por qué no hay ejecución",
                vec![muted(
                    &t,
                    r.reason
                        .clone()
                        .unwrap_or_else(|| "Todavía no empezó.".to_string()),
                )],
            ));
        }
        let tabs = div().into_any_element();
        // nothing here grows or shrinks: a section is as tall as its content
        let body: Vec<AnyElement> = body
            .into_iter()
            .map(|e| div().flex_none().w_full().child(e).into_any_element())
            .collect();
        let body: AnyElement = div()
            .id("agentmap-inspector-team")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.inspector_scroll)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .justify_start()
                    .gap(px(16.0))
                    .px(px(14.0))
                    .pb(px(14.0))
                    .children(body),
            )
            .into_any_element();
        self.inspector_shell(top, title.into_any_element(), confirm, tabs, body)
    }
}
