use super::*;

impl ProfilesEditor {
    // ----- small builders ---------------------------------------------------------------------

    pub(super) fn btn(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        label: &str,
        ghost: bool,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let this = cx.entity();
        let on = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            this.update(cx, |s, cx| f(s, cx));
        };
        if ghost {
            GhostButton::new(id, &self.theme, label.to_string())
                .on_click(on)
                .into_any_element()
        } else {
            Button::tonal(id, &self.theme, label.to_string())
                .on_click(on)
                .into_any_element()
        }
    }

    pub(super) fn select(
        &mut self,
        cx: &mut Context<Self>,
        id: &'static str,
        options: Vec<(String, String, bool)>,
        selected: &str,
        f: impl Fn(&mut Self, &str, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let theme = self.theme;
        let to_opts = |o: &[(String, String, bool)]| -> Vec<SelectOption> {
            o.iter()
                .map(|(v, l, dis)| SelectOption::new(v.clone(), l.clone()).disabled(*dis))
                .collect()
        };
        let entity = match self.selects.get_mut(id) {
            Some(slot) => {
                if slot.options != options {
                    slot.options = options.clone();
                    slot.entity
                        .update(cx, |s, cx| s.set_options(to_opts(&options), cx));
                }
                slot.entity.update(cx, |s, cx| {
                    s.set_theme(theme, cx);
                    s.select_value(selected, cx);
                });
                slot.entity.clone()
            }
            None => {
                let entity = cx.new(|cx| {
                    Select::new(id, theme, cx)
                        .options(to_opts(&options))
                        .with_value(selected)
                        .width(220.0)
                });
                let sub = cx.subscribe(&entity, move |this, select, ev: &SelectEvent, cx| {
                    let SelectEvent::Changed(_) = ev;
                    if let Some(v) = select.read(cx).value().cloned() {
                        f(this, &v, cx);
                    }
                });
                self.selects.insert(
                    id,
                    SelectSlot {
                        entity: entity.clone(),
                        options,
                        _sub: sub,
                    },
                );
                entity
            }
        };
        entity.into_any_element()
    }

    pub(super) fn input(&self, f: &Entity<TextField>, width: f32) -> AnyElement {
        div()
            .w(px(width))
            .max_w_full()
            .flex()
            .child(f.clone())
            .into_any_element()
    }

    pub(super) fn chips(&self, cx: &mut Context<Self>, list: &'static str, items: &[String]) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut wrap = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.0));
        for (i, item) in items.iter().enumerate() {
            let this = cx.entity();
            wrap = wrap.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(24.0))
                    .pl(px(9.0))
                    .pr(px(4.0))
                    .rounded(px(Radius::CHIP))
                    .bg(c.surface_3)
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.text)
                    .child(SharedString::from(item.clone()))
                    .child(
                        div()
                            .id(SharedString::from(format!("chip-x-{list}-{i}")))
                            .size(px(16.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(Radius::CHIP))
                            .cursor_pointer()
                            .hover(|s| s.bg(c.surface_4))
                            .on_click(move |_, _, cx| {
                                this.update(cx, |s, cx| s.remove_item(list, i, cx))
                            })
                            .child(icon(Icon::Close, 12.0, c.muted)),
                    ),
            );
        }
        wrap.into_any_element()
    }


    pub(super) fn list_group(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut rows: Vec<AnyElement> = Vec::new();
        if !self.loaded {
            rows.push(plain_row(note(&t, "Leyendo los perfiles…")).into_any_element());
        } else if self.entries.is_empty() {
            rows.push(
                plain_row(note(
                    &t,
                    "Aún no hay perfiles. Crea uno con «Nuevo perfil» o añade las plantillas iniciales.",
                ))
                .into_any_element(),
            );
        }
        if self.loaded && !self.entries.is_empty() {
            for (title, indices) in group_entries(&self.entries) {
                if indices.is_empty() {
                    continue;
                }
                rows.push(
                    div()
                        .px(px(16.0))
                        .pt(px(8.0))
                        .pb(px(2.0))
                        .text_size(px(ty.ui_size_xs))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.muted)
                        .child(SharedString::from(format!("{title} ({})", indices.len())))
                        .into_any_element(),
                );
                for i in indices {
                    rows.push(self.list_row(i, cx));
                }
            }
        }

        // actions under the list
        let mut actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(8.0))
            .px(px(16.0))
            .py(px(6.0));
        actions = actions
            .child(self.btn(
                cx,
                "profiles-templates",
                "Plantillas iniciales",
                true,
                |s, cx| s.ask_templates(cx),
            ))
            .child(self.btn(cx, "profiles-import", "Importar", true, |s, cx| {
                s.show_import = !s.show_import;
                cx.notify();
            }))
            .child(
                self.btn(cx, "profiles-reload", "Volver a leer", true, |s, cx| {
                    s.reload(cx)
                }),
            )
            .child(self.btn(
                cx,
                "profiles-install",
                "Instalar perfiles…",
                true,
                |s, cx| {
                    s.show_install = !s.show_install;
                    cx.notify();
                },
            ));
        rows.push(actions.into_any_element());

        if self.show_install {
            rows.push(
                plain_row(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(note(
                            &t,
                            "Instala los perfiles incluidos en %APPDATA%\\Selachi\\agents. Elige el paquete; los archivos que ya tengas no se sobrescriben.",
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(self.btn(
                                    cx,
                                    "profiles-install-principales",
                                    "Principales",
                                    false,
                                    |s, cx| s.install("principales", cx),
                                ))
                                .child(self.btn(
                                    cx,
                                    "profiles-install-especializados",
                                    "Especializados",
                                    false,
                                    |s, cx| s.install("especializados", cx),
                                ))
                                .child(self.btn(
                                    cx,
                                    "profiles-install-todos",
                                    "Todos",
                                    false,
                                    |s, cx| s.install("todos", cx),
                                ))
                                .child(self.btn(cx, "profiles-install-no", "Cancelar", true, |s, cx| {
                                    s.show_install = false;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
            );
        }

        if let Some(Confirm::Templates(names)) = &self.confirm {
            let dir = profiles::global_dir(&self.data_dir);
            let text = format!(
                "Se crearán {} perfiles globales en {}: {}. No se sobrescribe nada.",
                names.len(),
                dir.display(),
                names.join(", ")
            );
            rows.push(
                plain_row(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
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
                                    "profiles-templates-go",
                                    "Crear plantillas",
                                    false,
                                    |s, cx| s.create_templates(cx),
                                ))
                                .child(self.btn(
                                    cx,
                                    "profiles-templates-no",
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
        if self.show_import {
            rows.push(
                plain_row(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(note(
                            &t,
                            "Importa un perfil .toml, un subagente de Claude Code (.claude/agents/*.md) o el TOML del portapapeles. Se abre como borrador; no se guarda hasta que pulses Guardar.",
                        ))
                        .child(self.input(&self.inputs.import.clone(), 520.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(self.btn(cx, "profiles-import-file", "Desde archivo", false, |s, cx| {
                                    s.import_file(cx)
                                }))
                                .child(self.btn(cx, "profiles-import-clip", "Desde el portapapeles", false, |s, cx| {
                                    s.import_clipboard(cx)
                                })),
                        ),
                )
                .into_any_element(),
            );
        }
        let new_btn = self.btn(cx, "profiles-new", "Nuevo perfil", false, |s, cx| {
            s.start_new(None, cx)
        });
        group_with_action(&t, "Perfiles", new_btn, rows).into_any_element()
    }

    /// One row of the profile list (the same row in every category group).
    fn list_row(&mut self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let Some(e) = self.entries.get(i).cloned() else {
            return div().into_any_element();
        };
        let selected_path = self.draft.as_ref().and_then(|d| d.origin.clone());
        let sel = selected_path.as_ref() == Some(&e.path);
        let (title, desc, mark) = match &e.profile {
            Ok(p) => (
                e.title(),
                p.description.clone(),
                Some(AgentMark::from_name(p.agent.trim_start_matches("acp:"))),
            ),
            Err(msg) => (e.title(), format!("Archivo con errores: {msg}"), None),
        };
        let invalid = e.profile.is_err();
        let badge = status_pill(&t, e.scope.label(), PillTone::Neutral);
        let menu_items = {
            let view = cx.entity();
            let (v1, v2, v4) = (view.clone(), view.clone(), view);
            let profile = e.profile.ok();
            let (dup, toml) = (profile.clone(), profile);
            vec![
                MenuItem::action("edit", "Editar")
                    .icon(Icon::Edit)
                    .on_select(move |_, cx| v1.update(cx, |s, cx| s.select_entry(i, cx))),
                MenuItem::action("duplicate", "Duplicar")
                    .icon(Icon::Copy)
                    .disabled(dup.is_none())
                    .on_select(move |_, cx| {
                        if let Some(p) = dup.clone() {
                            v2.update(cx, |s, cx| s.start_new(Some(p), cx));
                        }
                    }),
                MenuItem::action("copy-toml", "Copiar TOML")
                    .icon(Icon::Copy)
                    .disabled(toml.is_none())
                    .on_select(move |_, cx| {
                        if let Some(p) = toml.as_ref() {
                            cx.write_to_clipboard(ClipboardItem::new_string(profiles::to_toml(p)));
                        }
                    }),
                MenuItem::separator(),
                MenuItem::action("delete", "Eliminar")
                    .icon(Icon::Trash)
                    .danger(true)
                    .on_select(move |_, cx| {
                        // Opens the profile and asks, like the trash button of its form.
                        v4.update(cx, |s, cx| {
                            s.select_entry(i, cx);
                            s.confirm = Some(Confirm::Delete);
                            cx.notify();
                        });
                    }),
            ]
        };
        let row_menu = self.row_menus.get(format!("profile-{i}"));
        row_menu
            .wrap(
                format!("ctx-profile-row-{i}"),
                &t,
                menu_items,
                div()
                    .id(SharedString::from(format!("profile-row-{i}")))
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
                    .on_click(cx.listener(move |s, _, _, cx| s.select_entry(i, cx)))
                    .child(match mark {
                        Some(m) => ui_kit::agent_icon(m, 16.0, c.muted).into_any_element(),
                        None => icon(Icon::Alert, 16.0, c.error).into_any_element(),
                    })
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
                            .when(!desc.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(px(ty.ui_size_sm))
                                        .text_color(c.muted)
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(SharedString::from(desc)),
                                )
                            }),
                    )
                    .child(badge),
            )
            .into_any_element()
    }
}
