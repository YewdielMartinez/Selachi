//! The slash palette overlay and the info popover (context, MCP, modes, Remote Control) of the
//! composer. Everything shown is what the agent reported; what it cannot do is greyed out with
//! the reason (`chat_core::slash::why_disabled`).

use agents_driver::{AgentKind, ControlRequest};
use chat_core::slash::{Feature, REMOTE_CONTROL, why_disabled};

use super::*;

/// " · $0.42" when the agent reported the cost, " · ≈ $0.42 (estimado)" when it is our table;
/// empty without a cost.
fn cost_suffix(usd: Option<f64>, exact: bool) -> String {
    match usd {
        Some(u) if u > 0.0 && exact => format!(" · {}", crate::util::format_cost(u)),
        Some(u) if u > 0.0 => format!(" · ≈ {} (estimado)", crate::util::format_cost(u)),
        _ => String::new(),
    }
}

fn status_color(status: &str, c: &theme::Colors) -> gpui::Rgba {
    match status {
        "connected" | "ready" | "ok" => c.success,
        "failed" | "error" => c.error,
        "needs-auth" | "pending" | "connecting" => c.warning,
        _ => c.muted,
    }
}

fn status_label(status: &str) -> String {
    match status {
        "connected" => "conectado".into(),
        "failed" => "falló".into(),
        "needs-auth" => "requiere iniciar sesión".into(),
        "pending" | "connecting" => "conectando".into(),
        "disabled" => "desactivado".into(),
        other => other.to_string(),
    }
}

fn tools_label(n: usize) -> String {
    match n {
        0 => "sin herramientas listadas".into(),
        1 => "1 herramienta".into(),
        n => format!("{n} herramientas"),
    }
}

fn is_bad(status: &str) -> bool {
    matches!(status, "failed" | "needs-auth" | "error")
}

impl Composer {
    /// The `/` palette above the field.
    pub(super) fn slash_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sl = self.slash.as_ref()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let body: AnyElement = if sl.items.is_empty() {
            div()
                .px(px(10.0))
                .py(px(8.0))
                .text_color(c.muted)
                .child(if self.state.commands.is_empty() {
                    "Este agente no ha informado de comandos todavía"
                } else {
                    "Sin coincidencias"
                })
                .into_any_element()
        } else {
            let mut rows: Vec<AnyElement> = Vec::new();
            let mut last_group: Option<String> = None;
            for (i, cmd) in sl.items.iter().enumerate() {
                // The items come grouped by source: a header above the first item of each group.
                let group = crate::slash::group_label(cmd);
                if last_group.as_ref() != Some(&group) {
                    rows.push(
                        div()
                            .w_full()
                            .min_w_0()
                            .px(px(10.0))
                            .pt(px(6.0))
                            .pb(px(2.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child(SharedString::from(group.clone()))
                            .into_any_element(),
                    );
                    last_group = Some(group);
                }
                let tag = crate::slash::origin_label(cmd.origin);
                let mut label = format!("/{}", cmd.name);
                if let Some(h) = &cmd.hint {
                    label.push(' ');
                    label.push_str(h);
                }
                let hint = (!cmd.description.is_empty()).then(|| {
                    let d = cmd.description.lines().next().unwrap_or("");
                    SharedString::from(d.to_string())
                });
                let lead = div()
                    .w(px(66.0))
                    .flex_none()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(tag))
                    .into_any_element();
                rows.push(
                    menu_row(
                        SharedString::from(format!("slash-{}", cmd.name)),
                        &t,
                        Some(lead),
                        label,
                        hint,
                        i == sl.selected,
                        true,
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.accept_slash(Some(i), cx);
                        }),
                    )
                    .into_any_element(),
                );
            }
            div().flex().flex_col().children(rows).into_any_element()
        };
        Some(
            div()
                .absolute()
                .bottom(relative(1.0))
                .left(px(0.0))
                .mb(px(8.0))
                .w(px(460.0))
                .max_w_full()
                .p(px(6.0))
                .rounded(px(Radius::SM))
                .bg(c.surface_2)
                .border_1()
                .border_color(c.outline_soft)
                .occlude()
                .child(body)
                .into_any_element(),
        )
    }

    fn section_title(&self, text: &str) -> gpui::Div {
        let t = self.theme;
        div()
            .px(px(10.0))
            .pt(px(8.0))
            .pb(px(2.0))
            .text_size(px(t.typography.ui_size_sm))
            .text_color(t.colors.muted)
            .child(SharedString::from(text.to_string()))
    }

    fn note_line(&self, text: impl Into<SharedString>) -> gpui::Div {
        let t = self.theme;
        div()
            .px(px(10.0))
            .py(px(4.0))
            .text_size(px(t.typography.ui_size_sm))
            .text_color(t.colors.muted)
            .child(text.into())
    }

    /// Context window, modes, MCP servers and Remote Control, in one popover.
    pub(super) fn info_popover(&self, open: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let this = cx.entity();
        let btn = IconButton::new("cmp-info", &t, Icon::Plugin)
            .size(28.0)
            .tooltip("Contexto, MCP y comandos")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if matches!(this.popup, Some(Popup::Info)) {
                    this.close_popup(cx);
                } else {
                    this.open_info(cx);
                }
            }));
        let mut pop = Popover::new("cmp-info-pop", &t)
            .open(open)
            .placement(Placement::TopEnd)
            .width(380.0)
            .padding(6.0)
            .on_dismiss(move |_, cx| this.update(cx, |c, cx| c.close_popup(cx)))
            .trigger(btn);
        if !open {
            return pop.into_any_element();
        }
        let info = &self.state.info;
        let agent = self.state.agent.clone();
        let reason = |f: Feature| why_disabled(&agent, f);

        // --- context -------------------------------------------------------------------------
        let mut ctx = div().flex().flex_col();
        match (&info.context, self.state.context) {
            (Some(r), _) => {
                let pct = if r.max == 0 {
                    0.0
                } else {
                    r.used as f64 / r.max as f64 * 100.0
                };
                ctx = ctx.child(self.note_line(format!(
                    "{} de {} tokens ({:.0}%)",
                    format_tokens(r.used),
                    format_tokens(r.max),
                    pct
                )));
                for (name, tokens) in r.categories.iter().take(6) {
                    ctx = ctx.child(
                        div()
                            .px(px(10.0))
                            .flex()
                            .flex_row()
                            .justify_between()
                            .text_size(px(t.typography.ui_size_sm))
                            .text_color(c.text)
                            .child(SharedString::from(name.clone()))
                            .child(SharedString::from(format_tokens(*tokens))),
                    );
                }
            }
            (None, Some(u)) => {
                ctx = ctx.child(self.note_line(format!(
                    "{} de {} tokens ({:.0}%), aproximado por el último turno",
                    format_tokens(u.used_tokens),
                    format_tokens(u.window_tokens),
                    u.percent
                )));
                if let Some(why) =
                    reason(Feature::ContextDetail).filter(|_| !info.caps.context_usage)
                {
                    ctx = ctx.child(self.note_line(why));
                }
            }
            (None, None) => {
                ctx = ctx.child(self.note_line(
                    "Sin datos todavía: el agente informa del contexto después del primer turno.",
                ));
            }
        }
        if info.caps.context_usage {
            ctx = ctx.child(menu_row(
                "info-ctx-refresh",
                &t,
                None,
                "Actualizar",
                None,
                false,
                true,
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.emit(ComposerEvent::Control(ControlRequest::ContextUsage));
                }),
            ));
        }
        pop = pop.child(self.section_title("Contexto")).child(ctx);

        // --- tokens and automatic compaction ----------------------------------------------------
        let hyg = &self.state.hygiene;
        let mut tok = div().flex().flex_col();
        match hyg.last_turn {
            Some(last) => {
                tok = tok.child(self.note_line(format!(
                    "Último turno: entrada {} · salida {} · caché leída {}{}",
                    crate::util::format_tokens(last.input),
                    crate::util::format_tokens(last.output),
                    crate::util::format_tokens(last.cache_read),
                    cost_suffix(last.cost_usd, last.cost_exact),
                )));
            }
            None => tok = tok.child(self.note_line("Sin turnos todavía.")),
        }
        if hyg.totals.tokens() > 0 {
            let total = hyg.totals;
            tok = tok.child(self.note_line(format!(
                "Hilo: entrada {} · salida {} · caché leída {}{}",
                crate::util::format_tokens(total.input),
                crate::util::format_tokens(total.output),
                crate::util::format_tokens(total.cache_read),
                cost_suffix(Some(total.cost_usd()), total.cost_is_exact()),
            )));
        }
        if let Some(ci) = hyg.compact {
            let (desc, enabled) = if !ci.native {
                (
                    "Este agente no compacta desde Selachi: abre un hilo nuevo si el contexto crece."
                        .to_string(),
                    false,
                )
            } else if !ci.enabled {
                ("Desactivada en Ajustes › Agentes.".to_string(), true)
            } else {
                (
                    format!("Al terminar un turno, por encima del {} %.", ci.at_percent),
                    true,
                )
            };
            let thread_id = hyg.thread;
            let hub = self.hub.clone();
            let on = ci.thread_on;
            tok = tok.child(menu_row(
                "info-compact-thread",
                &t,
                None,
                "Compactar automáticamente en este hilo",
                Some(SharedString::from(desc)),
                on,
                enabled,
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    if let Some(id) = thread_id {
                        hub.update(cx, |h, _| {
                            let _ = h.set_thread_auto_compact(id, !on);
                        });
                    }
                }),
            ));
        }
        pop = pop
            .child(self.section_title("Tokens y compactación"))
            .child(tok);

        // --- modes the agent lists (ACP) ------------------------------------------------------
        if !info.modes.is_empty() && self.state.agent != AgentKind::ClaudeCode {
            let mut modes = div().flex().flex_col();
            for m in &info.modes {
                let id = m.id.clone();
                modes = modes.child(menu_row(
                    SharedString::from(format!("info-mode-{}", m.id)),
                    &t,
                    None,
                    m.label.clone(),
                    m.description.clone().map(SharedString::from),
                    info.current_mode.as_deref() == Some(m.id.as_str()),
                    info.caps.live_mode,
                    cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(ComposerEvent::SetAgentMode(id.clone()));
                    }),
                ));
            }
            pop = pop
                .child(self.section_title("Modo del agente"))
                .child(modes);
        }

        // --- MCP ------------------------------------------------------------------------------
        let mut mcp = div().flex().flex_col();
        match &info.mcp {
            Some(servers) if servers.is_empty() => {
                mcp = mcp.child(self.note_line("Ningún servidor MCP configurado en esta sesión."));
            }
            Some(servers) => {
                for s in servers {
                    let name = s.name.clone();
                    let bad = is_bad(&s.status);
                    let line = match &s.error {
                        Some(e) => format!("{} · {e}", status_label(&s.status)),
                        None => format!(
                            "{} · {}",
                            status_label(&s.status),
                            tools_label(s.tools.len())
                        ),
                    };
                    let lead = div()
                        .size(px(8.0))
                        .flex_none()
                        .rounded(px(4.0))
                        .bg(status_color(&s.status, &c))
                        .into_any_element();
                    mcp = mcp.child(menu_row(
                        SharedString::from(format!("info-mcp-{}", s.name)),
                        &t,
                        Some(lead),
                        s.name.clone(),
                        Some(line.into()),
                        false,
                        info.caps.mcp && bad,
                        cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(ComposerEvent::Control(ControlRequest::McpReconnect(
                                name.clone(),
                            )));
                            cx.emit(ComposerEvent::Control(ControlRequest::McpStatus));
                        }),
                    ));
                }
                if info.caps.mcp && servers.iter().any(|s| is_bad(&s.status)) {
                    mcp = mcp.child(
                        self.note_line("Pulsa un servidor con problemas para reconectarlo."),
                    );
                }
            }
            None => {
                let why = reason(Feature::Mcp).filter(|_| !info.caps.mcp);
                mcp = mcp.child(self.note_line(match why {
                    Some(w) => w.to_string(),
                    None => "El agente informa de sus servidores MCP al empezar la sesión: envía un mensaje.".to_string(),
                }));
            }
        }
        if info.caps.mcp {
            mcp = mcp.child(menu_row(
                "info-mcp-refresh",
                &t,
                None,
                "Actualizar",
                None,
                false,
                true,
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.emit(ComposerEvent::Control(ControlRequest::McpStatus));
                }),
            ));
        }
        pop = pop.child(self.section_title("Servidores MCP")).child(mcp);

        // --- Remote Control ---------------------------------------------------------------------
        let rc_reason = reason(Feature::RemoteControl).unwrap_or(REMOTE_CONTROL);
        pop = pop
            .child(self.section_title("Remote Control"))
            .child(menu_row(
                "info-remote",
                &t,
                Some(icon(Icon::Alert, 16.0, c.muted).into_any_element()),
                "No disponible",
                Some(rc_reason.to_string().into()),
                false,
                false,
                |_, _, _| {},
            ));
        pop.into_any_element()
    }
}
