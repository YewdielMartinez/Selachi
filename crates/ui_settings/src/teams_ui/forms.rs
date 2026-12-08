use super::*;
use super::widgets::{agent_options, mono_preview};

impl TeamsEditor {
    pub(super) fn form_groups(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match self.draft.as_ref().map(|d| matches!(d.item, Item::Role(_))) {
            Some(true) => self.role_form(cx),
            Some(false) => self.team_form(cx),
            None => Vec::new(),
        }
    }

    fn role_form(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = self.theme;
        let narrow = self.narrow;
        let Some(role) = self.form_role(cx) else {
            return Vec::new();
        };
        let issues: Vec<Issue> = if self.attempted || !role.name.is_empty() {
            self.issues(cx)
        } else {
            self.issues(cx)
                .into_iter()
                .filter(|i| i.field != "name")
                .collect()
        };
        vec![
            self.role_identity_group(cx, t, narrow, &issues),
            self.role_when_group(cx, t, &role, &issues),
            self.role_runtime_group(cx, t, narrow, &role, &issues),
            self.actions_row(cx),
        ]
    }

    fn role_identity_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        narrow: bool,
        issues: &[Issue],
    ) -> AnyElement {
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        let scope_row = self.scope_row(cx);
        let name = self.input(&self.inputs.name.clone(), 280.0);
        let label = self.input(&self.inputs.label.clone(), 280.0);
        let desc = self.input(&self.inputs.description.clone(), 420.0);
        let focus = self.input(&self.inputs.focus.clone(), 520.0);
        let output = self.input(&self.inputs.output.clone(), 520.0);
        let identity = group(
            &t,
            Some("Rol"),
            vec![
                scope_row,
                row(&t, narrow, "Nombre", Some("La clave que usan los equipos. Único en su carpeta.".into()), name, issue("name")).into_any_element(),
                row(&t, narrow, "Nombre visible", Some("Cómo aparece en el mapa y en los informes.".into()), label, None).into_any_element(),
                row(&t, narrow, "Descripción", None, desc, None).into_any_element(),
                row(&t, narrow, "Qué hace", Some("Su enfoque: qué revisa o qué cambia.".into()), focus, issue("focus")).into_any_element(),
                row(&t, narrow, "Cómo informa", Some("Formato del informe: hallazgos con severidad, archivos, parches propuestos…".into()), output, None).into_any_element(),
            ],
        );
        identity.into_any_element()
    }

    fn role_when_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        role: &Role,
        issues: &[Issue],
    ) -> AnyElement {
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        // when
        let when_chips = self.chips(cx, "when", &role.when);
        let when_input = self.input(&self.inputs.when.clone(), 420.0);
        let when_group = group(
            &t,
            Some("Cuándo participa"),
            vec![plain_row(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(note(&t, "Sin patrones participa siempre. Con patrones, solo si algún archivo tocado coincide (se omite si no)."))
                    .child(when_chips)
                    .child(when_input)
                    .children(issue("when").map(|m| div().text_size(px(t.typography.ui_size_sm)).text_color(t.colors.error).child(m))),
            )
            .into_any_element()],
        );
        when_group.into_any_element()
    }

    fn role_runtime_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        narrow: bool,
        role: &Role,
        issues: &[Issue],
    ) -> AnyElement {
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        // agent
        let agent_now = role.agent.clone().unwrap_or_default();
        let agent_sel = self.select(
            cx,
            "team-role-agent",
            agent_options(),
            &agent_now,
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Role(r) = &mut d.item {
                        r.agent = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        let mut profile_opts: Vec<(String, String, bool)> =
            vec![("".into(), "Ninguno".into(), false)];
        let mut names: Vec<String> = self.profiles.iter().map(|p| p.name.clone()).collect();
        names.sort_by_key(|n| n.to_lowercase());
        names.dedup();
        for n in &names {
            profile_opts.push((n.clone(), n.clone(), false));
        }
        let profile_now = role.profile.clone().unwrap_or_default();
        if !profile_now.is_empty() && !names.contains(&profile_now) {
            profile_opts.push((
                profile_now.clone(),
                format!("{profile_now} (no existe)"),
                false,
            ));
        }
        let profile_sel = self.select(
            cx,
            "team-role-profile",
            profile_opts,
            &profile_now,
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Role(r) = &mut d.item {
                        r.profile = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        let mut effort_opts: Vec<(String, String, bool)> =
            vec![("".into(), "Por defecto".into(), false)];
        effort_opts.extend(profiles::EFFORTS.iter().map(|e| {
            (
                (*e).to_string(),
                profiles::effort_label(e).to_string(),
                false,
            )
        }));
        let effort_sel = self.select(
            cx,
            "team-role-effort",
            effort_opts,
            role.effort.as_deref().unwrap_or(""),
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Role(r) = &mut d.item {
                        r.effort = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        let max = self.limits.max_permission.clone();
        let mut perm_opts: Vec<(String, String, bool)> = vec![(
            "".into(),
            "El del perfil (solo lectura si no hay)".into(),
            false,
        )];
        for p in profiles::PERMISSIONS {
            let above = profiles::clamp_permission(p, &max).1;
            perm_opts.push((
                p.to_string(),
                profiles::permission_label(p).to_string(),
                above,
            ));
        }
        let perm_sel = self.select(
            cx,
            "team-role-permission",
            perm_opts,
            role.permission.as_deref().unwrap_or(""),
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Role(r) = &mut d.item {
                        r.permission = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        let mut appr_opts: Vec<(String, String, bool)> =
            vec![("".into(), "El de Delegación".into(), false)];
        for a in profiles::APPROVAL_MODES {
            let above =
                profiles::approvals_rank(a) > profiles::approvals_rank(&self.limits.approvals);
            appr_opts.push((
                a.to_string(),
                profiles::approvals_label(a).to_string(),
                above,
            ));
        }
        let appr_sel = self.select(
            cx,
            "team-role-approvals",
            appr_opts,
            role.approvals.as_deref().unwrap_or(""),
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Role(r) = &mut d.item {
                        r.approvals = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        let cmd_chips = self.chips(cx, "allowed_commands", &role.allowed_commands);
        let cmd_input = self.input(&self.inputs.command.clone(), 420.0);
        let model = self.input(&self.inputs.model.clone(), 240.0);
        let timeout = self.input(&self.inputs.timeout.clone(), 120.0);
        let budget = self.input(&self.inputs.budget.clone(), 160.0);
        let editing = role.permission.as_deref().is_some_and(|p| p != "read-only");
        let runtime = group(
            &t,
            Some("Cómo se ejecuta"),
            vec![
                row(&t, narrow, "Perfil de subagente", Some("Sus instrucciones, herramientas y límites se aplican al rol.".into()), profile_sel, issue("agent")).into_any_element(),
                row(&t, narrow, "Agente", Some("Obligatorio si no hay perfil.".into()), agent_sel, None).into_any_element(),
                row(&t, narrow, "Modelo", None, model, None).into_any_element(),
                row(&t, narrow, "Esfuerzo", None, effort_sel, None).into_any_element(),
                row(
                    &t,
                    narrow,
                    "Permiso",
                    Some(if editing {
                        "Un rol que edita trabaja siempre en su propio worktree. Nunca supera el permiso de quien lanza el equipo.".into()
                    } else {
                        "Los revisores van en solo lectura. Nunca supera el permiso de quien lanza el equipo.".into()
                    }),
                    perm_sel,
                    None,
                )
                .into_any_element(),
                row(&t, narrow, "Tiempo máximo (min)", None, timeout, issue("timeout")).into_any_element(),
                row(&t, narrow, "Presupuesto (tokens)", Some("De este rol; el equipo tiene el suyo.".into()), budget, issue("budget_tokens")).into_any_element(),
                row(&t, narrow, "Aprobación de comandos", None, appr_sel, None).into_any_element(),
                plain_row(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(note(&t, "Comandos aprobados sin preguntar con «Solo comandos permitidos»."))
                        .child(cmd_chips)
                        .child(cmd_input)
                        .children(issue("allowed_commands").map(|m| div().text_size(px(t.typography.ui_size_sm)).text_color(t.colors.error).child(m))),
                )
                .into_any_element(),
            ],
        );
        runtime.into_any_element()
    }

    fn team_form(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = self.theme;
        let narrow = self.narrow;
        let Some(team) = self.form_team(cx) else {
            return Vec::new();
        };
        let issues: Vec<Issue> = if self.attempted || !team.name.is_empty() {
            self.issues(cx)
        } else {
            self.issues(cx)
                .into_iter()
                .filter(|i| i.field != "name")
                .collect()
        };
        let meta = self.team_meta_group(cx, t, narrow, &team, &issues);
        let known = self.roles_known();
        vec![
            meta,
            self.team_roles_group(cx, t, narrow, &team, &known, &issues),
            self.team_limits_group(t, narrow, &issues),
            self.team_dry_group(cx, t, &team, &known),
            self.actions_row(cx),
        ]
    }

    fn team_meta_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        narrow: bool,
        team: &Team,
        issues: &[Issue],
    ) -> AnyElement {
        let c = t.colors;
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        let scope_row = self.scope_row(cx);
        let name = self.input(&self.inputs.name.clone(), 280.0);
        let desc = self.input(&self.inputs.description.clone(), 420.0);
        let mode_ix = MODES.iter().position(|(m, _)| *m == team.mode).unwrap_or(0);
        let this = cx.entity();
        let mode_control =
            SegmentedControl::new("team-mode", &t, MODES.map(|(_, l)| SharedString::from(l)))
                .selected(mode_ix)
                .track(c.surface_2)
                .on_change(move |ix, _, cx| {
                    this.update(cx, |s, cx| {
                        s.edit(cx, |d| {
                            if let Item::Team(tm) = &mut d.item {
                                tm.mode = MODES[ix.min(2)].0.to_string();
                            }
                        })
                    })
                });
        let mode_desc = match team.mode.as_str() {
            "review" => "Un rol hace el cambio en su worktree y los demás revisan su diff después.",
            "synthesis" => {
                "Todos opinan en paralelo y un rol (o tú, el orquestador) junta los informes."
            }
            _ => "La misma tarea a todos los roles a la vez, cada uno desde su rol.",
        };
        let identity = group(
            &t,
            Some("Equipo"),
            vec![
                scope_row,
                row(&t, narrow, "Nombre", None, name, issue("name")).into_any_element(),
                row(&t, narrow, "Descripción", None, desc, None).into_any_element(),
                row(
                    &t,
                    narrow,
                    "Modo",
                    Some(mode_desc.into()),
                    mode_control,
                    None,
                )
                .into_any_element(),
            ],
        );
        identity.into_any_element()
    }

    fn team_roles_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        narrow: bool,
        team: &Team,
        known: &[Role],
        issues: &[Issue],
    ) -> AnyElement {
        let c = t.colors;
        let ty = t.typography;
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        // roles: toggles
        let mut chips = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.0));
        if known.is_empty() {
            chips = chips.child(note(&t, "No hay roles todavía: crea uno con «Nuevo rol»."));
        }
        for (i, r) in known.iter().enumerate() {
            let on = team.roles.iter().any(|x| x.eq_ignore_ascii_case(&r.name));
            let name = r.name.clone();
            let this = cx.entity();
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("team-role-toggle-{i}")))
                    .h(px(28.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(Radius::PILL))
                    .cursor_pointer()
                    .text_size(px(ty.ui_size_md))
                    .when(on, |d| d.bg(c.surface_4).text_color(c.text))
                    .when(!on, |d| {
                        d.bg(c.surface_2)
                            .text_color(c.muted)
                            .hover(|s| s.bg(c.surface_3))
                    })
                    .child(icon(
                        if on { Icon::Check } else { Icon::Plus },
                        12.0,
                        if on { c.text } else { c.muted },
                    ))
                    .child(SharedString::from(r.shown_name().to_string()))
                    .on_click(move |_, _, cx| {
                        let name = name.clone();
                        this.update(cx, |s, cx| {
                            s.edit(cx, |d| {
                                if let Item::Team(tm) = &mut d.item {
                                    if let Some(p) =
                                        tm.roles.iter().position(|x| x.eq_ignore_ascii_case(&name))
                                    {
                                        tm.roles.remove(p);
                                    } else {
                                        tm.roles.push(name);
                                    }
                                    let left = tm.roles.clone();
                                    if tm.executor.as_ref().is_some_and(|e| {
                                        !left.iter().any(|r| r.eq_ignore_ascii_case(e))
                                    }) {
                                        tm.executor = None;
                                    }
                                }
                            })
                        })
                    }),
            );
        }
        let mut role_rows: Vec<AnyElement> = vec![
            plain_row(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(note(
                        &t,
                        "Elige los roles del equipo; la tarea llega a cada uno.",
                    ))
                    .child(chips)
                    .children(issue("roles").map(|m| {
                        div()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.error)
                            .child(m)
                    })),
            )
            .into_any_element(),
        ];
        let team_roles: Vec<Role> = known
            .iter()
            .filter(|r| team.roles.iter().any(|x| x.eq_ignore_ascii_case(&r.name)))
            .cloned()
            .collect();
        if team.mode == "review" {
            let mut opts: Vec<(String, String, bool)> =
                vec![("".into(), "Elige uno".into(), false)];
            opts.extend(
                team_roles
                    .iter()
                    .map(|r| (r.name.clone(), r.shown_name().to_string(), false)),
            );
            let sel = self.select(
                cx,
                "team-executor",
                opts,
                team.executor.as_deref().unwrap_or(""),
                |s, v, cx| {
                    let v = v.to_string();
                    s.edit(cx, |d| {
                        if let Item::Team(tm) = &mut d.item {
                            tm.executor = Some(v).filter(|v| !v.is_empty());
                        }
                    });
                },
            );
            role_rows.push(
                row(
                    &t,
                    narrow,
                    "Ejecutor",
                    Some("El rol que hace el cambio; los demás revisan su diff.".into()),
                    sel,
                    issue("executor"),
                )
                .into_any_element(),
            );
        }
        let mut synth_opts: Vec<(String, String, bool)> = vec![(
            "".into(),
            "El orquestador que lanza el equipo".into(),
            false,
        )];
        synth_opts.extend(
            known
                .iter()
                .map(|r| (r.name.clone(), r.shown_name().to_string(), false)),
        );
        let synth_sel = self.select(
            cx,
            "team-synth",
            synth_opts,
            team.synthesizer.as_deref().unwrap_or(""),
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Team(tm) = &mut d.item {
                        tm.synthesizer = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        role_rows.push(
            row(
                &t,
                narrow,
                "Síntesis",
                Some("Quién junta los informes: conflictos, prioridades y qué aplicar. Un rol que no está en el equipo también vale.".into()),
                synth_sel,
                issue("synthesizer"),
            )
            .into_any_element(),
        );
        let roles_group = group(&t, Some("Roles"), role_rows);
        roles_group.into_any_element()
    }

    fn team_limits_group(&mut self, t: Theme, narrow: bool, issues: &[Issue]) -> AnyElement {
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        let conc = self.input(&self.inputs.concurrency.clone(), 100.0);
        let budget = self.input(&self.inputs.budget.clone(), 160.0);
        let limits = group(
            &t,
            Some("Límites"),
            vec![
                row(
                    &t,
                    narrow,
                    "A la vez",
                    Some("Roles en paralelo, sin pasar del máximo de Delegación.".into()),
                    conc,
                    issue("max_concurrent"),
                )
                .into_any_element(),
                row(
                    &t,
                    narrow,
                    "Presupuesto del equipo (tokens)",
                    Some("La suma de todos los roles; cada rol puede tener el suyo.".into()),
                    budget,
                    issue("budget_tokens"),
                )
                .into_any_element(),
            ],
        );
        limits.into_any_element()
    }

    fn team_dry_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        team: &Team,
        known: &[Role],
    ) -> AnyElement {
        // dry run
        let dry_toggle = self.btn(
            cx,
            "team-dry-run",
            if self.show_dry_run {
                "Ocultar prueba en seco"
            } else {
                "Prueba en seco"
            },
            true,
            |s, cx| {
                s.show_dry_run = !s.show_dry_run;
                cx.notify();
            },
        );
        let mut dry_rows: Vec<AnyElement> = Vec::new();
        if self.show_dry_run {
            let task = self.inputs.task.read(cx).text().to_string();
            let runs = teams::dry_run(team, known, &self.profiles, &task, &self.limits);
            dry_rows.push(plain_row(
                div().flex().flex_col().gap(px(8.0))
                    .child(note(&t, "La tarea de prueba. No se ejecuta nada: ves lo que recibiría cada rol y los límites que aplicarían."))
                    .child(self.input(&self.inputs.task.clone(), 520.0)),
            ).into_any_element());
            if runs.is_empty() {
                dry_rows.push(plain_row(note(&t, "Elige al menos un rol.")).into_any_element());
            }
            for r in &runs {
                dry_rows.push(plain_row(self.dry_run_card(r)).into_any_element());
            }
            if team.mode == "synthesis" && team.synthesizer.is_none() {
                dry_rows.push(plain_row(note(&t, "Síntesis: la hace el orquestador que lanza el equipo; recibe los informes juntos, sin una ejecución extra.")).into_any_element());
            }
        }
        let dry = group_with_action(&t, "Prueba en seco", dry_toggle, dry_rows);
        dry.into_any_element()
    }

    fn dry_run_card(&self, r: &RoleDryRun) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let line = |label: &str, value: String| -> AnyElement {
            div()
                .flex()
                .flex_row()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(130.0))
                        .flex_none()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(label.to_string())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(ty.ui_size_md))
                        .text_color(c.text)
                        .child(SharedString::from(value)),
                )
                .into_any_element()
        };
        let e = &r.effective;
        let mut col = div().flex().flex_col().gap(px(6.0)).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(ty.ui_size_md))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.text)
                        .child(SharedString::from(r.label.clone())),
                )
                .when(!r.phase.is_empty(), |d| {
                    d.child(status_pill(&t, r.phase, PillTone::Neutral))
                }),
        );
        col = col
            .child(line(
                "Permiso",
                profiles::permission_label(&e.permission).to_string(),
            ))
            .child(line(
                "Worktree",
                if e.worktree { "sí, propio" } else { "no" }.to_string(),
            ))
            .child(line(
                "Tiempo máximo",
                crate::delegation_ui::minutes_text(e.timeout_secs) + " min",
            ))
            .child(line(
                "Presupuesto",
                e.budget_tokens
                    .map_or("el de Delegación".to_string(), |b| format!("{b} tokens")),
            ))
            .child(line(
                "Aprobación",
                profiles::approvals_label(&e.approvals).to_string(),
            ));
        for n in e.notes.iter().chain(r.notes.iter()) {
            col = col.child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(format!("· {n}"))),
            );
        }
        col = col.child(mono_preview(
            &t,
            SharedString::from(format!("team-dry-prompt-{}", r.role)),
            &r.prompt,
        ));
        col.into_any_element()
    }
}
