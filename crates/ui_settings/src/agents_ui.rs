//! Agents section: detected CLIs, default permission, Claude statusLine hook, usage options.

use gpui::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement, SharedString, Styled, div,
    prelude::*, px,
};
use store::config::{PermissionDefault, WeekStart};
use ui_kit::{GhostButton, Spinner, agent_icon};

use crate::agents::{AgentStatus, AgentsState, rows as agent_rows};
use crate::ui::{self, PillTone, group_with_action, plain_row, row, status_pill};
use crate::view::{AgentsTab, SettingsView};

const WEEK_DAYS: [(&str, &str, WeekStart); 7] = [
    ("monday", "Lunes", WeekStart::Monday),
    ("tuesday", "Martes", WeekStart::Tuesday),
    ("wednesday", "Miércoles", WeekStart::Wednesday),
    ("thursday", "Jueves", WeekStart::Thursday),
    ("friday", "Viernes", WeekStart::Friday),
    ("saturday", "Sábado", WeekStart::Saturday),
    ("sunday", "Domingo", WeekStart::Sunday),
];

impl SettingsView {
    /// Run `agents_driver::detect()` on the background executor (once per opening, or when
    /// forced by "Volver a comprobar").
    pub(crate) fn ensure_agents(&mut self, force: bool, cx: &mut Context<Self>) {
        if matches!(self.agents, AgentsState::Detecting)
            || (!force && matches!(self.agents, AgentsState::Done(_)))
        {
            return;
        }
        self.agents = AgentsState::Detecting;
        self.load_updates_cache();
        cx.notify();
        self.agents_task = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { agents_driver::detect() })
                .await;
            let rows = agent_rows(&found);
            let _ = this.update(cx, |s, cx| {
                s.agents = AgentsState::Done(rows);
                s.agents_task = None;
                cx.notify();
            });
        }));
    }

    pub(crate) fn agents_section(
        &mut self,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;

        let tabs = self
            .segmented(
                cx,
                "agents-tab",
                ["Agentes y delegación", "Perfiles", "Equipos"],
                match self.agents_tab {
                    AgentsTab::General => 0,
                    AgentsTab::Profiles => 1,
                    AgentsTab::Teams => 2,
                },
                |s, ix, cx| {
                    s.agents_tab = match ix {
                        1 => AgentsTab::Profiles,
                        2 => AgentsTab::Teams,
                        _ => AgentsTab::General,
                    };
                    cx.notify();
                },
            )
            .into_any_element();
        if self.agents_tab == AgentsTab::Teams {
            let editor = self.teams_editor(cx);
            let project = self.cwd.as_deref().map(crate::profiles::find_project_root);
            let limits = crate::profiles::Limits::from_delegation(&self.cfg.delegation);
            let theme = self.theme;
            editor.update(cx, |e, cx| {
                e.set_theme(theme, cx);
                e.set_narrow(narrow, cx);
                e.set_project(project, cx);
                e.set_limits(limits, cx);
            });
            return vec![tabs, editor.into_any_element()];
        }
        if self.agents_tab == AgentsTab::Profiles {
            let editor = self.profile_editor(cx);
            let project = self.cwd.as_deref().map(crate::profiles::find_project_root);
            let limits = crate::profiles::Limits::from_delegation(&self.cfg.delegation);
            let theme = self.theme;
            editor.update(cx, |e, cx| {
                e.set_theme(theme, cx);
                e.set_narrow(narrow, cx);
                e.set_project(project, cx);
                e.set_limits(limits, cx);
            });
            return vec![tabs, editor.into_any_element()];
        }

        let recheck = GhostButton::new("agents-recheck", &t, "Volver a comprobar")
            .on_click(cx.listener(|s, _, _, cx| s.ensure_agents(true, cx)));
        let recheck = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(self.updates_check_button(cx))
            .child(recheck);
        let mut list: Vec<AnyElement> = Vec::new();
        match &self.agents {
            AgentsState::Unknown | AgentsState::Detecting => {
                list.push(
                    plain_row(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .text_color(c.muted)
                            .child(Spinner::new(c.accent))
                            .child("Buscando los CLI de agentes…"),
                    )
                    .into_any_element(),
                );
            }
            AgentsState::Done(rows) => {
                let rows = rows.clone();
                for r in &rows {
                    let tone = match r.status {
                        AgentStatus::Ready => PillTone::Ok,
                        AgentStatus::Installed => PillTone::Neutral,
                        AgentStatus::LoginMissing => PillTone::Warn,
                        AgentStatus::NotInstalled => PillTone::Neutral,
                    };
                    let muted_out = r.status == AgentStatus::NotInstalled;
                    let detail = match (&r.version, &r.path) {
                        (Some(v), Some(p)) => format!("{v} · {}", p.display()),
                        (None, Some(p)) => p.display().to_string(),
                        _ => "No se encontró en el PATH.".to_string(),
                    };
                    let extra = self.update_extra(r, cx);
                    let main = div()
                        .id(SharedString::from(format!("agent-{}", r.name)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .w_full()
                        .min_w_0()
                        .px(px(16.0))
                        .py(px(10.0))
                        .child(agent_icon(
                            r.mark,
                            18.0,
                            if muted_out { c.outline } else { c.text },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .text_size(px(ty.ui_size_md))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if muted_out { c.muted } else { c.text })
                                        .child(SharedString::from(r.name.clone())),
                                )
                                .child(
                                    div()
                                        .text_size(px(ty.ui_size_sm))
                                        .text_color(c.muted)
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(SharedString::from(detail)),
                                ),
                        )
                        .child(status_pill(&t, r.status.label(), tone));
                    list.push(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .min_w_0()
                            .child(main)
                            .children(extra)
                            .into_any_element(),
                    );
                }
            }
        }
        let detected = group_with_action(&t, "CLI detectados", recheck, list);

        let perm_value = match self.cfg.agents.permission_default {
            PermissionDefault::Ask => "ask",
            PermissionDefault::AcceptEdits => "accept_edits",
            PermissionDefault::ReadOnly => "read_only",
            PermissionDefault::Full => "full",
        };
        let permission = self.select(
            cx,
            "permission",
            vec![
                ("ask".into(), "Preguntar".into()),
                ("accept_edits".into(), "Aceptar ediciones".into()),
                ("read_only".into(), "Solo lectura".into()),
                ("full".into(), "Acceso completo".into()),
            ],
            perm_value,
            |s, v, cx| {
                let p = match v {
                    "accept_edits" => PermissionDefault::AcceptEdits,
                    "read_only" => PermissionDefault::ReadOnly,
                    "full" => PermissionDefault::Full,
                    _ => PermissionDefault::Ask,
                };
                s.edit_cfg(cx, |c| c.agents.permission_default = p);
            },
        );
        let week_value = WEEK_DAYS
            .iter()
            .find(|(_, _, w)| *w == self.cfg.agents.usage_week_start)
            .map_or("monday", |(id, _, _)| *id);
        let week = self.select(
            cx,
            "week-start",
            WEEK_DAYS
                .iter()
                .map(|(id, label, _)| ((*id).to_string(), (*label).to_string()))
                .collect(),
            week_value,
            |s, v, cx| {
                if let Some((_, _, w)) = WEEK_DAYS.iter().find(|(id, _, _)| *id == v) {
                    let w = *w;
                    s.edit_cfg(cx, |c| c.agents.usage_week_start = w);
                }
            },
        );
        let estimates = self.toggle(
            cx,
            "show-estimates",
            self.cfg.agents.show_estimates,
            |s, on, cx| {
                s.edit_cfg(cx, |c| c.agents.show_estimates = on);
            },
        );

        let memory_value = self.cfg.agents.memory_kb.to_string();
        let memory_cap = self.select(
            cx,
            "memory-kb",
            [0u32, 2, 4, 8, 16, 32]
                .iter()
                .map(|kb| {
                    let label = match kb {
                        0 => "Desactivada".to_string(),
                        _ => format!("{kb} KB"),
                    };
                    (kb.to_string(), label)
                })
                .collect(),
            memory_value.as_str(),
            |s, v, cx| {
                if let Ok(kb) = v.parse::<u32>() {
                    s.edit_cfg(cx, |c| c.agents.memory_kb = kb);
                }
            },
        );

        // Compactación automática (Claude Code: `/compact` al terminar un turno por encima del umbral).
        let ac = self
            .cfg
            .agents
            .auto_compact
            .get("claude")
            .copied()
            .unwrap_or_default();
        let ac_on = self.toggle(cx, "auto-compact", ac.enabled, |s, on, cx| {
            s.edit_cfg(cx, |c| {
                c.agents
                    .auto_compact
                    .entry("claude".into())
                    .or_default()
                    .enabled = on;
            });
        });
        let ac_value = ac.at_percent.to_string();
        let ac_threshold = self.select(
            cx,
            "auto-compact-at",
            [50u8, 60, 70, 75, 80, 85, 90, 95]
                .iter()
                .map(|p| (p.to_string(), format!("{p} %")))
                .collect(),
            ac_value.as_str(),
            |s, v, cx| {
                if let Ok(p) = v.parse::<u8>() {
                    s.edit_cfg(cx, |c| {
                        c.agents
                            .auto_compact
                            .entry("claude".into())
                            .or_default()
                            .at_percent = p;
                    });
                }
            },
        );

        // `[agents.live_limits]`: the panel asks each provider's usage endpoint only while it is open.
        let live = self.cfg.agents.live_limits;
        let live_opencode = self.toggle(cx, "live-limits-opencode", live.opencode, |s, on, cx| {
            s.edit_cfg(cx, |c| c.agents.live_limits.opencode = on);
        });
        let live_claude = self.toggle(cx, "live-limits-claude", live.claude, |s, on, cx| {
            s.edit_cfg(cx, |c| c.agents.live_limits.claude = on);
        });
        let live_codex = self.toggle(cx, "live-limits-codex", live.codex, |s, on, cx| {
            s.edit_cfg(cx, |c| c.agents.live_limits.codex = on);
        });

        let delegation = self.delegation_groups(narrow, cx);
        let accounts = self.claude_accounts_group(narrow, cx);
        let mut out = vec![
            tabs,
            detected.into_any_element(),
            ui::group(
                &t,
                Some("Permisos"),
                vec![
                    row(
                        &t,
                        narrow,
                        "Permiso por defecto",
                        Some("Con qué permiso empiezan los hilos nuevos (los existentes no cambian). «Acceso completo» no se aplica solo: se elige en cada hilo, y aquí los hilos nuevos empiezan en «Aceptar ediciones».".into()),
                        permission,
                        None,
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
            ui::group(
                &t,
                Some("Uso"),
                vec![
                    row(&t, narrow, "La semana empieza el", Some("Primer día de la semana del resumen semanal de uso (panel de uso y barra).".into()), week, None)
                        .into_any_element(),
                    row(
                        &t,
                        narrow,
                        "Mostrar estimados",
                        Some("Cuando no hay datos oficiales, muestra una estimación marcada como tal (costes, pronóstico y el total semanal local). Desactivado, solo se ven cifras oficiales o declaradas por el agente. Nunca se inventa un porcentaje.".into()),
                        estimates,
                        None,
                    )
                    .into_any_element(),
                    row(
                        &t,
                        narrow,
                        "Memoria del proyecto: tope",
                        Some("Las notas «type: memory» del proyecto se envían al agente al empezar cada sesión de chat, hasta este tamaño. Cada chat puede desactivarla.".into()),
                        memory_cap,
                        None,
                    )
                    .into_any_element(),
                    row(
                        &t,
                        narrow,
                        "Límites en línea de OpenCode Go",
                        Some("Consulta los límites de uso de tu suscripción Go (API documentada). Solo mientras el panel de Uso está abierto, cada 5 min. Sin clave de OpenCode, no aparece.".into()),
                        live_opencode,
                        None,
                    )
                    .into_any_element(),
                    row(
                        &t,
                        narrow,
                        "Límites en línea de Claude",
                        Some("Consulta los límites de 5 h y semanal de Claude Code. API no oficial, puede cambiar. Solo mientras el panel de Uso está abierto. Nunca renueva tokens: si caducan, lo indica.".into()),
                        live_claude,
                        None,
                    )
                    .into_any_element(),
                    row(
                        &t,
                        narrow,
                        "Límites en línea de Codex",
                        Some("Consulta los límites de uso de Codex. API no oficial, puede cambiar. Solo mientras el panel de Uso está abierto. Usa tu sesión de Codex sin renovarla.".into()),
                        live_codex,
                        None,
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
        ];
        out.push(
            ui::group(
                &t,
                Some("Compactación"),
                vec![
                    row(&t, narrow, "Compactar al terminar un turno", Some("Cuando el contexto de un hilo de Claude Code supera el umbral, al acabar el turno Selachi envía /compact. Nunca a mitad de un turno ni dos veces seguidas sin mensajes nuevos. Cada hilo puede desactivarlo en su panel de tokens.".into()), ac_on, None)
                        .into_any_element(),
                    row(&t, narrow, "Umbral de contexto", Some("Porcentaje de la ventana de contexto a partir del cual se compacta. Solo Claude Code compacta desde Selachi; en otros agentes aparece el aviso.".into()), ac_threshold, None)
                        .into_any_element(),
                ],
            )
            .into_any_element(),
        );
        out.extend(delegation);
        out.push(accounts);
        out
    }
}
