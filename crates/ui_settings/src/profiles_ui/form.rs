use super::*;

/// The catalog name of a profile's agent (`None` for `acp:<command>`).
fn catalog_agent(agent: &str) -> Option<&'static str> {
    agents_driver::catalog::AGENTS
        .iter()
        .copied()
        .find(|a| a.eq_ignore_ascii_case(agent.trim()))
}

/// «consultada hace 5 min» for the age of a fetched list.
fn age_text(fetched_ms: i64) -> String {
    if fetched_ms <= 0 {
        return "nunca consultada".into();
    }
    let s = agents_driver::catalog::now_ms().saturating_sub(fetched_ms) / 1000;
    match s {
        0..=89 => "consultada ahora".into(),
        90..=5399 => format!("consultada hace {} min", s / 60),
        5400..=172_799 => format!("consultada hace {} h", s / 3600),
        _ => format!("consultada hace {} días", s / 86_400),
    }
}
fn mono_preview(theme: &Theme, id: &'static str, text: &str) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    ScrollArea::new(id, theme)
        .w_full()
        .max_h(px(260.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(Radius::CONTROL))
        .bg(c.surface_2)
        .font_family(ty.mono_family)
        .text_size(px(ty.ui_size_sm))
        .text_color(c.text)
        .child(SharedString::from(text.to_string()))
        .into_any_element()
}

impl ProfilesEditor {
    pub(super) fn form_groups(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = self.theme;
        let narrow = self.narrow;
        let Some(d) = self.draft.clone() else {
            return Vec::new();
        };
        let issues = if self.attempted || !d.profile.name.is_empty() || d.origin.is_some() {
            self.issues(cx)
        } else {
            // a fresh draft does not shout about the empty name until the first save
            self.issues(cx)
                .into_iter()
                .filter(|i| i.field != "name")
                .collect()
        };
        let (form, _) = self.form_profile(cx);
        vec![
            self.identity_group(cx, t, narrow, &d, &issues, &form),
            self.instructions_group(t, &issues),
            self.tools_group(cx, t, narrow, &d, &issues),
            self.approvals_group(cx, t, narrow, &d, &issues),
            self.context_group(cx, t, narrow, &d, &issues),
            self.scope_group(cx, t, narrow, &d, &issues),
            self.prompt_group(cx, t, narrow, &form),
            self.buttons_group(cx, t, &d),
        ]
    }

    /// The "Modelo" row: a select over the agent's own list, or free text without one. Returns the
    /// row and the efforts that list offers (the fixed levels without a list).
    fn model_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        narrow: bool,
        d: &Draft,
        form: &Profile,
    ) -> (AnyElement, Vec<String>) {
        // models and efforts come from what the agent itself reported; without a list the fixed
        // levels and a free-text model apply
        let cat_agent = catalog_agent(&d.profile.agent);
        let listed = cat_agent
            .and_then(|a| self.catalog.get(a))
            .filter(|m| !m.models.is_empty())
            .cloned();
        let form_model = form.model.clone().unwrap_or_default();
        let offered: Vec<String> = match &listed {
            Some(m) => m.effort_options(Some(form_model.as_str()).filter(|m| !m.is_empty())),
            None => profiles::EFFORTS.iter().map(|e| (*e).to_string()).collect(),
        };

        // ---- model: a Select over the agent's own list (or free text without one) + refresh ----
        let model_control: AnyElement = match &listed {
            Some(m) => {
                let mut opts: Vec<(String, String, bool)> =
                    vec![("".into(), "Por defecto del agente".into(), false)];
                for e in m.models.iter().filter(|e| e.available) {
                    let label = if e.label == e.id || e.label.is_empty() {
                        e.id.clone()
                    } else {
                        format!("{} · {}", e.label, e.id)
                    };
                    let label = if e.default {
                        format!("{label} (por defecto)")
                    } else {
                        label
                    };
                    opts.push((e.id.clone(), label, false));
                }
                if !form_model.is_empty() && m.find(&form_model).is_none() {
                    opts.push((
                        form_model.clone(),
                        format!("{form_model} (no listado)"),
                        false,
                    ));
                }
                let current = m
                    .find(&form_model)
                    .map(|(e, _)| e.id.clone())
                    .unwrap_or_else(|| form_model.clone());
                self.select(cx, "profile-model", opts, &current, |s, v, cx| {
                    let v = v.to_string();
                    s.inputs.model.update(cx, |f, cx| f.set_text(&v, cx));
                    // an effort the new model does not offer is dropped
                    let offered = s
                        .draft
                        .as_ref()
                        .and_then(|d| catalog_agent(&d.profile.agent))
                        .and_then(|a| s.catalog.get(a))
                        .map(|m| m.effort_options(Some(v.as_str()).filter(|x| !x.is_empty())));
                    s.edit(cx, |d| {
                        if let (Some(o), Some(e)) = (&offered, d.profile.effort.clone())
                            && !o.contains(&e)
                        {
                            d.profile.effort = None;
                        }
                    });
                })
            }
            None => self.input(&self.inputs.model.clone(), 240.0),
        };
        let models_note: String = match (cat_agent, &listed) {
            (None, _) => "Este agente no publica su lista de modelos: escribe el nombre.".into(),
            (Some(_), Some(m)) => format!(
                "Lista del propio agente ({}), {}.{}",
                m.source,
                age_text(m.fetched_ms),
                m.error
                    .as_deref()
                    .map(|e| format!(" Última actualización fallida: {e}"))
                    .unwrap_or_default()
            ),
            (Some(a), None) => match self.catalog.get(a).and_then(|m| m.error.as_deref()) {
                Some(e) => format!("No se pudo leer la lista: {e}"),
                None => "Sin lista todavía: pulsa «Actualizar lista» para preguntársela al agente."
                    .into(),
            },
        };
        let model_row: AnyElement = {
            let busy = self.models_busy.is_some();
            let refresh: Option<AnyElement> = cat_agent.map(|a| {
                let a = a.to_string();
                self.btn(
                    cx,
                    "profile-models-refresh",
                    if busy {
                        "Actualizando…"
                    } else {
                        "Actualizar lista"
                    },
                    true,
                    move |s, cx| s.refresh_models(&a, cx),
                )
            });
            let control = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(model_control)
                .children(refresh)
                .into_any_element();
            row(
                &t,
                narrow,
                "Modelo",
                Some(models_note.into()),
                control,
                None,
            )
            .into_any_element()
        };
        (model_row, offered)
    }

    fn identity_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        narrow: bool,
        d: &Draft,
        issues: &[Issue],
        form: &Profile,
    ) -> AnyElement {
        let c = t.colors;
        let (model_row, offered) = self.model_group(cx, t, narrow, d, form);
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        // ---- identity ----
        let scope_ix = usize::from(d.scope == Scope::Project);
        let this = cx.entity();
        let has_project = self.project_root.is_some();
        let scope_control: AnyElement = ui_kit::SegmentedControl::new(
            "profile-scope",
            &t,
            [SharedString::from("Global"), SharedString::from("Proyecto")],
        )
        .selected(scope_ix)
        .track(c.surface_2)
        .on_change(move |ix, _, cx| {
            this.update(cx, |s, cx| {
                let scope = if ix == 1 && s.project_root.is_some() {
                    Scope::Project
                } else {
                    Scope::Global
                };
                s.edit(cx, |d| d.scope = scope);
            })
        })
        .into_any_element();
        let scope_desc = match (&d.origin, has_project) {
            (_, false) => "Global (%APPDATA%\\Selachi\\agents). Abre un proyecto para guardar perfiles versionables.".to_string(),
            (_, true) => "Global: todos tus proyectos. Proyecto: .selachi\\agents, se puede versionar con git.".to_string(),
        };


        let category_sel = self.select(
            cx,
            "profile-category",
            vec![
                (String::new(), "Sin categoría".to_string(), false),
                ("principal".to_string(), "Principal".to_string(), false),
                (
                    "especializado".to_string(),
                    "Especializado".to_string(),
                    false,
                ),
            ],
            d.profile.category.as_deref().unwrap_or(""),
            |s, v, cx| {
                let v = Some(v.to_string()).filter(|v| !v.is_empty());
                s.edit(cx, |d| d.profile.category = v);
            },
        );

        let agent_value = if d.profile.agent.starts_with("acp") {
            "acp".to_string()
        } else {
            d.profile.agent.clone()
        };
        let mut agent_opts: Vec<(String, String, bool)> = DELEGATE_AGENTS
            .iter()
            .map(|(id, label)| ((*id).to_string(), (*label).to_string(), false))
            .collect();
        agent_opts.push(("acp".into(), "Otro agente (ACP)".into(), false));
        let agent_sel = self.select(cx, "profile-agent", agent_opts, &agent_value, |s, v, cx| {
            let v = v.to_string();
            s.edit(cx, |d| {
                d.profile.agent = if v == "acp" { "acp:".into() } else { v }
            });
        });
        let is_acp = d.profile.agent.starts_with("acp");


        let mut effort_opts: Vec<(String, String, bool)> =
            std::iter::once(("".to_string(), "Por defecto".to_string(), false))
                .chain(
                    offered
                        .iter()
                        .map(|e| (e.clone(), profiles::effort_label(e).to_string(), false)),
                )
                .collect();
        if let Some(cur) = d.profile.effort.as_deref().filter(|c| !c.is_empty())
            && !offered.iter().any(|o| o == cur)
        {
            effort_opts.push((
                cur.to_string(),
                format!("{} (el modelo no lo ofrece)", profiles::effort_label(cur)),
                false,
            ));
        }
        let effort_sel = self.select(
            cx,
            "profile-effort",
            effort_opts,
            d.profile.effort.as_deref().unwrap_or(""),
            |s, v, cx| {
                let v = Some(v.to_string()).filter(|v| !v.is_empty());
                s.edit(cx, |d| d.profile.effort = v);
            },
        );


        let max = self.limits.max_permission.clone();
        let perm_opts: Vec<(String, String, bool)> = profiles::PERMISSIONS
            .iter()
            .map(|p| {
                let above = profiles::clamp_permission(p, &max).1;
                let label = if above {
                    format!(
                        "{} (Delegación no lo permite)",
                        profiles::permission_label(p)
                    )
                } else {
                    profiles::permission_label(p).to_string()
                };
                ((*p).to_string(), label, above)
            })
            .collect();
        let perm_sel = self.select(
            cx,
            "profile-permission",
            perm_opts,
            &d.profile.permission,
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| d.profile.permission = v);
                s.clamp_draft_permission();
            },
        );
        let perm_note = {
            let (_, clamped) = profiles::clamp_permission(&d.profile.permission, &max);
            let base = format!(
                "Máximo de Delegación: {}. Nunca se supera.",
                profiles::permission_label(&max)
            );
            let _ = clamped;
            base
        };


        let worktree = {
            let this = cx.entity();
            ui_kit::Toggle::new("profile-worktree", &t)
                .on(d.profile.worktree)
                .on_change(move |on, _, cx| {
                    this.update(cx, |s, cx| s.edit(cx, |d| d.profile.worktree = on))
                })
        };


        let fmt_opts: Vec<(String, String, bool)> =
            [("text", "Texto"), ("json", "JSON"), ("diff", "Diff")]
                .iter()
                .map(|(v, l)| ((*v).to_string(), (*l).to_string(), false))
                .collect();
        let fmt_sel = self.select(
            cx,
            "profile-format",
            fmt_opts,
            &d.profile.output_format,
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| d.profile.output_format = v);
            },
        );


        let mut identity_rows = vec![
            row(
                &t,
                narrow,
                "Nombre",
                None,
                self.input(&self.inputs.name.clone(), 320.0),
                issue("name"),
            )
            .into_any_element(),
            row(
                &t,
                narrow,
                "Descripción",
                Some("Cuándo debe elegir este perfil el agente que delega.".into()),
                self.input(&self.inputs.description.clone(), 420.0),
                None,
            )
            .into_any_element(),
            row(
                &t,
                narrow,
                "Ámbito",
                Some(scope_desc.into()),
                scope_control,
                None,
            )
            .into_any_element(),
            row(
                &t,
                narrow,
                "Categoría",
                Some(
                    "Solo agrupa el perfil en la lista: Principales, Especializados u Otros."
                        .into(),
                ),
                category_sel,
                issue("category"),
            )
            .into_any_element(),
            row(&t, narrow, "Agente", None, agent_sel, issue("agent")).into_any_element(),
        ];
        if is_acp {
            identity_rows.push(
                row(
                    &t,
                    narrow,
                    "Comando ACP",
                    Some("Ejecutable que habla ACP por stdio.".into()),
                    self.input(&self.inputs.acp.clone(), 320.0),
                    None,
                )
                .into_any_element(),
            );
        }
        identity_rows.extend([
            model_row,
            row(&t, narrow, "Esfuerzo", None, effort_sel, issue("effort")).into_any_element(),
            row(
                &t,
                narrow,
                "Permiso",
                Some(perm_note.into()),
                perm_sel,
                issue("permission"),
            )
            .into_any_element(),
            row(
                &t,
                narrow,
                "Worktree propio",
                Some("Con «Aceptar ediciones» siempre se usa uno.".into()),
                worktree,
                None,
            )
            .into_any_element(),
            row(
                &t,
                narrow,
                "Tiempo máximo (minutos)",
                Some("Nunca más que el de Delegación.".into()),
                self.input(&self.inputs.timeout.clone(), 100.0),
                issue("timeout"),
            )
            .into_any_element(),
            row(
                &t,
                narrow,
                "Presupuesto (tokens)",
                Some("Tokens facturables de una ejecución. Vacío = sin límite propio.".into()),
                self.input(&self.inputs.budget.clone(), 160.0),
                issue("budget_tokens"),
            )
            .into_any_element(),
            row(
                &t,
                narrow,
                "Formato de salida",
                None,
                fmt_sel,
                issue("output_format"),
            )
            .into_any_element(),
        ]);
        let title = if d.origin.is_some() {
            "Editar perfil"
        } else {
            "Perfil nuevo"
        };
        group(&t, Some(title), identity_rows).into_any_element()
    }

    fn instructions_group(&mut self, t: Theme, issues: &[Issue]) -> AnyElement {
        let c = t.colors;
        let ty = t.typography;
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        // ---- instructions ----
        group(
            &t,
            Some("Instrucciones"),
            vec![plain_row(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(self.input(&self.inputs.instructions.clone(), 760.0))
                    .child(note(&t, "Markdown. Es el prompt de sistema (o el prefijo) que recibe el agente."))
                    .children(issue("instructions").map(|m| {
                        div().text_size(px(ty.ui_size_sm)).text_color(c.error).child(m)
                    })),
            )
            .into_any_element()],
        )
        .into_any_element()
    }

    fn tools_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        narrow: bool,
        d: &Draft,
        issues: &[Issue],
    ) -> AnyElement {
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        // ---- tools ----
        group(
            &t,
            Some("Herramientas"),
            vec![
                row(
                    &t,
                    narrow,
                    "Permitidas",
                    Some("Solo si el agente lo soporta. Vacío = las que traiga.".into()),
                    div()
                        .w(px(300.0))
                        .max_w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .items_end()
                        .child(self.chips(cx, "allowed_tools", &d.profile.allowed_tools))
                        .child(self.input(&self.inputs.allow.clone(), 300.0)),
                    None,
                )
                .into_any_element(),
                row(
                    &t,
                    narrow,
                    "Prohibidas",
                    None,
                    div()
                        .w(px(300.0))
                        .max_w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .items_end()
                        .child(self.chips(cx, "denied_tools", &d.profile.denied_tools))
                        .child(self.input(&self.inputs.deny.clone(), 300.0)),
                    issue("denied_tools"),
                )
                .into_any_element(),
            ],
        )
        .into_any_element()
    }

    fn approvals_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        narrow: bool,
        d: &Draft,
        issues: &[Issue],
    ) -> AnyElement {
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        // Approvals: a profile can only lower Delegación's mode, so the higher ones are disabled.
        let global_approvals = profiles::normalize_approvals(&self.limits.approvals);
        let mut approvals_opts: Vec<(String, String, bool)> =
            vec![(String::new(), "Heredar de Delegación".to_string(), false)];
        approvals_opts.extend(profiles::APPROVAL_MODES.iter().map(|m| {
            let above = profiles::approvals_rank(m) > profiles::approvals_rank(global_approvals);
            let label = if above {
                format!(
                    "{} (Delegación no lo permite)",
                    profiles::approvals_label(m)
                )
            } else {
                profiles::approvals_label(m).to_string()
            };
            ((*m).to_string(), label, above)
        }));
        let approvals_sel = self.select(
            cx,
            "profile-approvals",
            approvals_opts,
            d.profile.approvals.as_deref().unwrap_or(""),
            |s, v, cx| {
                let v = Some(v.to_string()).filter(|v| !v.is_empty());
                s.edit(cx, |d| d.profile.approvals = v);
            },
        );
        let approvals_note = format!(
            "Delegación: {}. Un perfil solo puede bajarlo, nunca subirlo.",
            profiles::approvals_label(global_approvals)
        );


        // ---- approvals ----
        let commands_err = self
            .add_errors
            .get("allowed_commands")
            .map(|m| SharedString::from(m.clone()))
            .or_else(|| issue("allowed_commands"));
        group(
            &t,
            Some("Aprobaciones"),
            vec![
                row(
                    &t,
                    narrow,
                    "Modo",
                    Some(approvals_note.into()),
                    approvals_sel,
                    issue("approvals"),
                )
                .into_any_element(),
                row(
                    &t,
                    narrow,
                    "Comandos permitidos",
                    Some("Con «Solo comandos permitidos», lo que case se aprueba solo (patrones como `cargo *`, `git diff *`). Un comando con `;`, `|`, `&&` o `>` nunca casa; `git push`, `git commit` y `rm -rf` fuera del proyecto se rechazan siempre.".into()),
                    div()
                        .w(px(300.0))
                        .max_w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .items_end()
                        .child(self.chips(cx, "allowed_commands", &d.profile.allowed_commands))
                        .child(self.input(&self.inputs.command.clone(), 300.0)),
                    commands_err,
                )
                .into_any_element(),
            ],
        )
        .into_any_element()
    }

    fn context_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        narrow: bool,
        d: &Draft,
        issues: &[Issue],
    ) -> AnyElement {
        let c = t.colors;
        let ty = t.typography;
        let has_project = self.project_root.is_some();
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        // ---- context files (only inside the project) ----
        let mut ctx_control = div()
            .w(px(360.0))
            .max_w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .items_end()
            .child(self.chips(cx, "context_files", &d.profile.context_files));
        if has_project {
            ctx_control = ctx_control.child(self.input(&self.inputs.context.clone(), 360.0));
            for (i, s) in self.suggestions.clone().into_iter().enumerate() {
                let value = s.clone();
                ctx_control =
                    ctx_control.child(
                        div()
                            .id(SharedString::from(format!("ctx-suggest-{i}")))
                            .w(px(360.0))
                            .max_w_full()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(Radius::CONTROL))
                            .bg(c.surface_2)
                            .hover(|st| st.bg(c.surface_3))
                            .cursor_pointer()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.text)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .on_click(cx.listener(move |st, _, _, cx| {
                                st.add_item("context_files", &value, cx)
                            }))
                            .child(SharedString::from(s)),
                    );
            }
        }
        let ctx_err = self
            .add_errors
            .get("context_files")
            .map(|m| SharedString::from(m.clone()))
            .or_else(|| issue("context_files"));
        group(
            &t,
            Some("Contexto"),
            vec![row(
                &t,
                narrow,
                "Archivos adjuntos",
                Some(
                    if has_project {
                        "Solo archivos de este proyecto (rutas relativas). Se adjuntan al prompt."
                    } else {
                        "Abre un proyecto para elegir archivos de contexto."
                    }
                    .into(),
                ),
                ctx_control,
                ctx_err,
            )
            .into_any_element()],
        )
        .into_any_element()
    }

    fn scope_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        narrow: bool,
        d: &Draft,
        issues: &[Issue],
    ) -> AnyElement {
        let c = t.colors;
        let ty = t.typography;
        let has_project = self.project_root.is_some();
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        let memory_toggle = {
            let this = cx.entity();
            ui_kit::Toggle::new("profile-memory", &t)
                .on(d.profile.memory)
                .on_change(move |on, _, cx| {
                    this.update(cx, |s, cx| {
                        s.edit(cx, |d| d.profile.memory = on);
                        s.refresh_memory(cx);
                    })
                })
        };
        // The memory file: its path, its size and "Abrir" (read once when the draft opens, after
        // saving and when the switch changes; never per frame).
        let memory_control = {
            let mut col = div().flex().flex_col().gap(px(6.0)).items_end();
            match (&self.memory_info, &self.project_root) {
                (Some(info), Some(root)) if d.profile.memory => {
                    let rel = info
                        .path
                        .strip_prefix(root)
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|_| info.path.display().to_string());
                    let size = info
                        .bytes
                        .map(crate::fmt::bytes)
                        .unwrap_or_else(|| "aún no existe".to_string());
                    let mut line = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.text)
                                .child(SharedString::from(rel)),
                        )
                        .child(note(&t, size));
                    if info.bytes.is_some() {
                        line = line.child(self.btn(
                            cx,
                            "profile-memory-open",
                            "Abrir",
                            true,
                            |s, cx| {
                                if let Some(info) = &s.memory_info {
                                    cx.emit(ProfilesEvent::OpenFile(info.path.clone()));
                                }
                            },
                        ));
                    }
                    col = col.child(line);
                }
                _ => {
                    col = col.child(note(&t, "Se lee al abrir el perfil y tras guardar."));
                }
            }
            col
        };


        // ---- scope, checks and role memory ----
        let mut scope_rows = vec![
            row(
                &t,
                narrow,
                "Puede escribir en",
                Some("Globs relativos al proyecto (p. ej. crates/api/**). Vacío = sin límite.".into()),
                self.input(&self.inputs.write_scope.clone(), 420.0),
                issue("write_scope"),
            )
            .into_any_element(),
            row(
                &t,
                narrow,
                "Verificación",
                Some("Selachi los ejecuta tras la tarea; si uno falla, la tarea falla.".into()),
                self.input(&self.inputs.checks.clone(), 420.0),
                issue("checks"),
            )
            .into_any_element(),
            row(
                &t,
                narrow,
                "Memoria del rol",
                Some("Adjunta .selachi\\memory\\<perfil>.md como contexto y pide al agente cerrar con «## Lecciones». Solo se escribe cuando tú lo pides.".into()),
                memory_toggle,
                None,
            )
            .into_any_element(),
        ];
        if d.profile.memory && has_project {
            scope_rows.push(
                row(
                    &t,
                    narrow,
                    "Archivo de memoria",
                    Some("Se lee al abrir y tras guardar; «Abrir» lo muestra en el visor.".into()),
                    memory_control,
                    None,
                )
                .into_any_element(),
            );
        }
        group(&t, Some("Alcance y verificación"), scope_rows).into_any_element()
    }

    fn prompt_group(
        &mut self,
        cx: &mut Context<Self>,
        t: Theme,
        narrow: bool,
        form: &Profile,
    ) -> AnyElement {
        // ---- final prompt + dry run ----
        let files: Vec<ContextFile> = profiles::context_files(form, self.project_root.as_deref());
        let task = self.inputs.task.read(cx).text().to_string();
        let prompt = profiles::final_prompt(
            form,
            if task.trim().is_empty() {
                SAMPLE_TASK
            } else {
                &task
            },
            &files,
        );
        let mut preview_rows = vec![
            row(
                &t,
                narrow,
                "Tarea de ejemplo",
                Some("Solo para esta vista previa.".into()),
                self.input(&self.inputs.task.clone(), 420.0),
                None,
            )
            .into_any_element(),
            plain_row(mono_preview(&t, "profile-prompt", &prompt)).into_any_element(),
        ];
        if self.show_dry_run {
            let e = profiles::effective(form, &self.limits);
            preview_rows.push(plain_row(self.dry_run_panel(&e, &files)).into_any_element());
        }
        let dry_btn = self.btn(
            cx,
            "profile-dry-run",
            if self.show_dry_run {
                "Ocultar la prueba en seco"
            } else {
                "Prueba en seco"
            },
            false,
            |s, cx| {
                s.show_dry_run = !s.show_dry_run;
                cx.notify();
            },
        );
        group_with_action(&t, "Prompt final", dry_btn, preview_rows).into_any_element()
    }

    fn buttons_group(&mut self, cx: &mut Context<Self>, t: Theme, d: &Draft) -> AnyElement {
        let c = t.colors;
        let ty = t.typography;
        // ---- buttons ----
        let dirty = d.dirty;
        let mut bar = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0));
        bar = bar.child(self.btn(cx, "profile-save", "Guardar", false, |s, cx| s.save(cx)));
        bar = bar.child(
            self.btn(cx, "profile-export", "Exportar TOML", true, |s, cx| {
                s.export(cx)
            }),
        );
        if d.origin.is_some() {
            bar = bar.child(
                self.btn(cx, "profile-duplicate", "Duplicar", true, |s, cx| {
                    let (mut p, _) = s.form_profile(cx);
                    p.name = format!("{} (copia)", p.name);
                    let scope = s.draft.as_ref().map_or(Scope::Global, |d| d.scope);
                    s.open_draft(
                        Draft {
                            profile: p,
                            scope,
                            origin: None,
                            dirty: true,
                        },
                        cx,
                    );
                }),
            );
            bar = bar.child(self.btn(cx, "profile-delete", "Eliminar", true, |s, cx| {
                s.confirm = Some(Confirm::Delete);
                cx.notify();
            }));
        }
        bar = bar.child(self.btn(cx, "profile-close", "Cerrar", true, |s, cx| {
            s.draft = None;
            s.confirm = None;
            cx.notify();
        }));
        if dirty {
            bar = bar.child(status_pill(&t, "Sin guardar", PillTone::Warn));
        }
        let mut footer = div().flex().flex_col().gap(px(10.0)).child(bar);
        if self.confirm == Some(Confirm::Delete) {
            let path = d
                .origin
                .clone()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            footer = footer.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .p(px(12.0))
                    .rounded(px(Radius::SM))
                    .bg(c.surface_2)
                    .child(
                        div()
                            .text_size(px(ty.ui_size_md))
                            .text_color(c.text)
                            .child(SharedString::from(format!("Se borrará el archivo {path}."))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(self.btn(
                                cx,
                                "profile-delete-go",
                                "Borrar el archivo",
                                false,
                                |s, cx| s.delete(cx),
                            ))
                            .child(
                                self.btn(cx, "profile-delete-no", "Cancelar", true, |s, cx| {
                                    s.confirm = None;
                                    cx.notify();
                                }),
                            ),
                    ),
            );
        }
        footer.into_any_element()
    }
}
