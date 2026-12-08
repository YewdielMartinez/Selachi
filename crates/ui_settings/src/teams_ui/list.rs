use super::*;

impl TeamsEditor {
    pub(super) fn list_group(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut rows: Vec<AnyElement> = Vec::new();
        if !self.loaded {
            rows.push(plain_row(note(&t, "Leyendo los equipos…")).into_any_element());
        } else if self.teams.is_empty() && self.roles.is_empty() {
            rows.push(
                plain_row(note(
                    &t,
                    "Aún no hay equipos ni roles. Crea un rol con «Nuevo rol», agrúpalos en un equipo, o añade las plantillas (tester, backend, frontend, ciberseguridad, buenas prácticas) y edítalas a tu gusto.",
                ))
                .into_any_element(),
            );
        }
        let selected = self.draft.as_ref().and_then(|d| d.origin.clone());
        let list_row = |id: SharedString,
                        sel: bool,
                        invalid: bool,
                        lead: Icon,
                        title: String,
                        desc: String,
                        badge: AnyElement| {
            div()
                .id(id)
                .min_w_0()
                .px(px(10.0))
                .py(px(8.0))
                .mx(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .rounded(px(Radius::PILL))
                .cursor_pointer()
                .when(sel, |d| d.bg(c.surface_3))
                .when(!sel, |d| d.hover(|s| s.bg(c.surface_2)))
                .child(icon(
                    if invalid { Icon::Alert } else { lead },
                    16.0,
                    if invalid { c.error } else { c.muted },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(ty.ui_size_md))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if invalid { c.error } else { c.text })
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(SharedString::from(title)),
                        )
                        .child(
                            div()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.muted)
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(SharedString::from(desc)),
                        ),
                )
                .child(badge)
        };
        for (i, e) in self.teams.iter().enumerate() {
            let (title, desc, invalid) = match &e.item {
                Ok(tm) => (
                    tm.name.clone(),
                    format!(
                        "{} · {} rol{}",
                        mode_label(&tm.mode),
                        tm.roles.len(),
                        if tm.roles.len() == 1 { "" } else { "es" }
                    ),
                    false,
                ),
                Err(msg) => (
                    e.title(|t| t.name.clone()),
                    format!("Archivo con errores: {msg}"),
                    true,
                ),
            };
            let el = list_row(
                SharedString::from(format!("team-row-{i}")),
                selected.as_ref() == Some(&e.path),
                invalid,
                Icon::Delegate,
                title,
                desc,
                status_pill(&t, e.scope.label(), PillTone::Neutral).into_any_element(),
            )
            .on_click(cx.listener(move |s, _, _, cx| s.select_team(i, cx)));
            let menu_items = {
                let view = cx.entity();
                let v2 = view.clone();
                vec![
                    MenuItem::action("edit", "Editar")
                        .icon(Icon::Edit)
                        .on_select(move |_, cx| view.update(cx, |s, cx| s.select_team(i, cx))),
                    MenuItem::separator(),
                    MenuItem::action("delete", "Eliminar")
                        .icon(Icon::Trash)
                        .danger(true)
                        .on_select(move |_, cx| {
                            // Opens it and asks, like the trash button of its form.
                            v2.update(cx, |s, cx| {
                                s.select_team(i, cx);
                                s.confirm = Some(Confirm::Delete);
                                cx.notify();
                            });
                        }),
                ]
            };
            rows.push(self.row_menus.get(format!("team-{i}")).wrap(
                format!("ctx-team-row-{i}"),
                &t,
                menu_items,
                el,
            ));
        }
        let team_count = rows.len();
        let _ = team_count;
        for (i, e) in self.roles.iter().enumerate() {
            let (title, desc, invalid) = match &e.item {
                Ok(r) => (
                    r.shown_name().to_string(),
                    if r.description.trim().is_empty() {
                        r.focus.lines().next().unwrap_or("").to_string()
                    } else {
                        r.description.clone()
                    },
                    false,
                ),
                Err(msg) => (
                    e.title(|r| r.name.clone()),
                    format!("Archivo con errores: {msg}"),
                    true,
                ),
            };
            let el = list_row(
                SharedString::from(format!("role-row-{i}")),
                selected.as_ref() == Some(&e.path),
                invalid,
                Icon::Node,
                format!("Rol · {title}"),
                desc,
                status_pill(&t, e.scope.label(), PillTone::Neutral).into_any_element(),
            )
            .on_click(cx.listener(move |s, _, _, cx| s.select_role(i, cx)));
            let menu_items = {
                let view = cx.entity();
                let v2 = view.clone();
                vec![
                    MenuItem::action("edit", "Editar")
                        .icon(Icon::Edit)
                        .on_select(move |_, cx| view.update(cx, |s, cx| s.select_role(i, cx))),
                    MenuItem::separator(),
                    MenuItem::action("delete", "Eliminar")
                        .icon(Icon::Trash)
                        .danger(true)
                        .on_select(move |_, cx| {
                            // Opens it and asks, like the trash button of its form.
                            v2.update(cx, |s, cx| {
                                s.select_role(i, cx);
                                s.confirm = Some(Confirm::Delete);
                                cx.notify();
                            });
                        }),
                ]
            };
            rows.push(self.row_menus.get(format!("role-{i}")).wrap(
                format!("ctx-role-row-{i}"),
                &t,
                menu_items,
                el,
            ));
        }
        let actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(8.0))
            .px(px(16.0))
            .py(px(6.0))
            .child(self.btn(cx, "teams-new-role", "Nuevo rol", true, |s, cx| {
                s.new_role(cx)
            }))
            .child(self.btn(
                cx,
                "teams-starters",
                "Plantillas iniciales",
                true,
                |s, cx| s.ask_starters(cx),
            ))
            .child(
                self.btn(cx, "teams-reload", "Volver a leer", true, |s, cx| {
                    s.reload(cx)
                }),
            );
        rows.push(actions.into_any_element());
        if let Some(Confirm::Starters(names)) = &self.confirm {
            let dir = teams::teams_dir(&self.data_dir, Scope::Global);
            let text = format!(
                "Se crearán {} archivos globales en {}: {}. Son ejemplos: edítalos o bórralos. No se sobrescribe nada.",
                names.len(),
                dir.display(),
                names.join(", ")
            );
            rows.push(
                plain_row(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            // the folder is a path: it breaks before a backslash, never inside a name
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(ty.ui_size_md))
                                .text_color(c.text)
                                .child(SharedString::from(text)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(self.btn(
                                    cx,
                                    "teams-starters-go",
                                    "Crear plantillas",
                                    false,
                                    |s, cx| s.create_starters(cx),
                                ))
                                .child(self.btn(
                                    cx,
                                    "teams-starters-no",
                                    "Cancelar",
                                    true,
                                    |s, cx| {
                                        s.confirm = None;
                                        cx.notify();
                                    },
                                )),
                        ),
                )
                .into_any_element(),
            );
        }
        let new_btn = self.btn(cx, "teams-new-team", "Nuevo equipo", false, |s, cx| {
            s.new_team(cx)
        });
        group_with_action(&t, "Equipos y roles", new_btn, rows).into_any_element()
    }


    pub(super) fn scope_row(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let Some(d) = self.draft.clone() else {
            return div().into_any_element();
        };
        let this = cx.entity();
        let control = SegmentedControl::new(
            "team-scope",
            &t,
            [SharedString::from("Global"), SharedString::from("Proyecto")],
        )
        .selected(usize::from(d.scope == Scope::Project))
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
        });
        let desc = if self.project_root.is_none() {
            "Global (%APPDATA%\\Selachi\\teams). Abre un proyecto para guardar equipos versionables.".to_string()
        } else {
            "Global: todos tus proyectos. Proyecto: .selachi\\teams, se puede versionar con git."
                .to_string()
        };
        row(
            &t,
            self.narrow,
            "Dónde se guarda",
            Some(desc.into()),
            control,
            None,
        )
        .into_any_element()
    }


    pub(super) fn actions_row(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let has_origin = self.draft.as_ref().is_some_and(|d| d.origin.is_some());
        let mut col = div().flex().flex_col().gap(px(10.0));
        let mut buttons = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(8.0))
            .child(self.btn(cx, "team-save", "Guardar", false, |s, cx| s.save(cx)));
        if has_origin {
            buttons = buttons.child(self.btn(cx, "team-delete", "Borrar", true, |s, cx| {
                s.confirm = Some(Confirm::Delete);
                cx.notify();
            }));
        }
        buttons = buttons.child(self.btn(cx, "team-close", "Cerrar", true, |s, cx| {
            s.draft = None;
            cx.notify();
        }));
        col = col.child(buttons);
        if matches!(self.confirm, Some(Confirm::Delete)) {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_md))
                            .text_color(c.text)
                            .child("¿Borrar este archivo? No se puede deshacer."),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(
                                self.btn(cx, "team-delete-go", "Borrar", false, |s, cx| {
                                    s.delete(cx)
                                }),
                            )
                            .child(self.btn(cx, "team-delete-no", "Cancelar", true, |s, cx| {
                                s.confirm = None;
                                cx.notify();
                            })),
                    ),
            );
        }
        plain_row(col).into_any_element()
    }
}
