//! The inspector of a Claude sub-agent: what it was asked, what it is doing, what it did and what it
//! answered. Everything comes from [`SubAgentDetail`] (pure, tested); this file only paints it.
//!
//! Nothing here polls: the panel re-renders when the chat state changes (the model reloads the
//! forest) and on the model's single live tick while some node runs, which is what moves the
//! elapsed time.

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::*, px,
};
use theme::Radius;
use ui_kit::{Icon, icon};

use crate::fmt;
use crate::inspector::{button, fact, mono_block, muted, section};
use crate::parts::{chip, lead_mark, node_status_color, status_color, status_mark};
use crate::subagents::{CallState, SubAgentDetail, subagent_detail};
use crate::tree::MapNode;
use crate::view::AgentMapView;

impl AgentMapView {
    /// Inspector for a sub-agent node: title and status on top, then one scrolling column.
    pub(crate) fn subagent_inspector(
        &mut self,
        node: &MapNode,
        top: AnyElement,
        now: i64,
        this: &Entity<AgentMapView>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let stack = self.facts_stacked();
        let forest = self.model.read(cx).forest().clone();
        let Some(ix) = forest.index_of(&node.key) else {
            return div().into_any_element();
        };
        let Some(d) = subagent_detail(&forest, ix, now) else {
            return div().into_any_element();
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
                            .child(SharedString::from(d.title.clone())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .when_some(status_mark(&t, node.status), |e, s| e.child(s))
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_md))
                            .text_color(node_status_color(&t, node))
                            .child(SharedString::from(d.status_label.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child(SharedString::from(d.elapsed.clone())),
                    )
                    .children(d.badges.iter().map(|b| chip(&t, b.clone()))),
            )
            .when_some(d.activity.clone(), |e, a| {
                e.child(
                    div()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.accent)
                        .child(SharedString::from(a)),
                )
            });

        let body = self.scroll_tab(
            "agentmap-subagent-body",
            self.subagent_sections(&d, stack, this),
            cx,
        );
        self.inspector_shell(
            top,
            title.into_any_element(),
            None,
            div().into_any_element(),
            body,
        )
    }

    fn subagent_sections(
        &self,
        d: &SubAgentDetail,
        stack: bool,
        this: &Entity<AgentMapView>,
    ) -> Vec<AnyElement> {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut out: Vec<AnyElement> = Vec::new();

        // ---- summary -------------------------------------------------------------------------
        let mut facts = vec![
            fact(&t, stack, "Estado", d.status_label.clone()),
            fact(&t, stack, "Duración", d.elapsed.clone()),
        ];
        if let Some(tk) = &d.tokens {
            facts.push(fact(&t, stack, "Tokens", tk.clone()));
        }
        if d.tool_uses > 0 {
            facts.push(fact(&t, stack, "Herramientas", d.tool_uses.to_string()));
        }
        out.push(section(&t, "Resumen", facts));

        // ---- prompt (collapsed by default) ----------------------------------------------------
        if !d.prompt.is_empty() {
            let open = self.sub_prompt_open;
            let label = if open {
                "Ocultar prompt"
            } else {
                "Mostrar prompt"
            };
            let mut body = vec![
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(button(
                        this,
                        &t,
                        "agentmap-subagent-prompt",
                        label,
                        true,
                        Box::new(|v, cx| {
                            v.sub_prompt_open = !v.sub_prompt_open;
                            cx.notify();
                        }),
                    ))
                    .child(muted(&t, fmt::lines(d.prompt_lines)))
                    .into_any_element(),
            ];
            if open {
                body.push(
                    div()
                        .id("agentmap-subagent-prompt-text")
                        .debug_selector(|| "agentmap-subagent-prompt-text".to_string())
                        .child(mono_block(
                            &t,
                            "agentmap-subagent-prompt-scroll",
                            &d.prompt,
                            220.0,
                        ))
                        .into_any_element(),
                );
            }
            out.push(section(&t, "Prompt", body));
        }

        // ---- live timeline ---------------------------------------------------------------------
        let mut rows: Vec<AnyElement> = Vec::new();
        if d.dropped > 0 {
            rows.push(muted(
                &t,
                format!("{} llamadas anteriores no se muestran.", d.dropped),
            ));
        }
        if d.timeline.is_empty() {
            rows.push(muted(&t, "Aún no usó herramientas."));
        }
        for (i, r) in d.timeline.iter().enumerate() {
            let color = match r.state {
                CallState::Running => c.accent,
                CallState::Ok => c.success,
                CallState::Failed => c.error,
            };
            let head = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_none().size(px(6.0)).rounded_full().bg(color))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_sm))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.text)
                        .child(SharedString::from(r.tool.clone())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.text)
                        .child(SharedString::from(r.args.clone())),
                )
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(SharedString::from(r.duration.clone())),
                );
            let mut row = div()
                .id(SharedString::from(format!("agentmap-subagent-call-{i}")))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(head);
            if let Some(res) = &r.result {
                row = row.child(
                    div()
                        .pl(px(14.0))
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(if r.state == CallState::Failed {
                            c.error
                        } else {
                            c.muted
                        })
                        .child(SharedString::from(res.clone())),
                );
            }
            rows.push(row.into_any_element());
        }
        out.push(section(&t, "Línea de tiempo", rows));

        // ---- its text and its final result -------------------------------------------------------
        if let Some(text) = &d.text {
            out.push(section(
                &t,
                "Respuesta",
                vec![mono_block(&t, "agentmap-subagent-text", text, 220.0)],
            ));
        }
        if let Some(res) = &d.result {
            out.push(section(
                &t,
                "Resultado final",
                vec![mono_block(&t, "agentmap-subagent-result", res, 260.0)],
            ));
        }

        // ---- nested sub-agents -------------------------------------------------------------------
        if !d.children.is_empty() {
            let kids: Vec<AnyElement> = d
                .children
                .iter()
                .enumerate()
                .map(|(i, ch)| {
                    let key = ch.key.clone();
                    let this = this.clone();
                    div()
                        .id(SharedString::from(format!("agentmap-subagent-child-{i}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(Radius::CONTROL))
                        .bg(c.surface_1)
                        .cursor_pointer()
                        .hover(|s| s.bg(c.surface_2))
                        .on_click(move |_, _, cx| {
                            let k = key.clone();
                            this.update(cx, |v, cx| v.select(Some(k), cx));
                        })
                        .child(
                            div()
                                .flex_none()
                                .size(px(6.0))
                                .rounded_full()
                                .bg(status_color(&t, ch.status)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_size(px(ty.ui_size_sm))
                                        .text_color(c.text)
                                        .child(SharedString::from(ch.title.clone())),
                                )
                                .when_some(ch.activity.clone(), |e, a| {
                                    e.child(
                                        div()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .text_size(px(ty.ui_size_xs))
                                            .text_color(c.accent)
                                            .child(SharedString::from(a)),
                                    )
                                }),
                        )
                        .child(icon(Icon::ChevronRight, 16.0, c.muted))
                        .into_any_element()
                })
                .collect();
            out.push(section(&t, "Subagentes", kids));
        }
        out
    }
}
