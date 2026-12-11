//! The "create a skill" dialog of the composer: opened by the fixed `+ Agregar skill…` row of the
//! `/` palette. It writes a `SKILL.md` (name, description and instructions) into the project or the
//! user's `.claude/skills`, or imports an existing one.

use super::*;

impl Composer {
    /// A small muted field label.
    pub(super) fn skill_label(&self, text: &str) -> gpui::Div {
        let t = self.theme;
        div()
            .flex_none()
            .text_size(px(t.typography.ui_size_sm))
            .text_color(t.colors.muted)
            .child(SharedString::from(text.to_string()))
    }

    /// The modal "Agregar skill" dialog, when the form is open.
    pub(super) fn skill_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.skill_form.as_ref()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let me = cx.entity();

        let scope = if form.user_scope {
            crate::slash::SkillScope::User
        } else {
            crate::slash::SkillScope::Project
        };
        let dir = crate::slash::skill_dir(
            scope,
            self.state.project_root.as_deref(),
            crate::slash::home_dir().as_deref(),
        );
        let name = self.skill_name.read(cx).text().to_string();
        let description = self.skill_desc.read(cx).text().to_string();
        let ready = !name.trim().is_empty() && !description.trim().is_empty();
        let slug = crate::slash::skill_slug(&name);
        let target = match &dir {
            Some(d) => crate::util::tail_path(&d.join(&slug).join("SKILL.md"), 4),
            None => match scope {
                crate::slash::SkillScope::Project => {
                    "Sin carpeta de proyecto: guarda la skill en tu usuario".to_string()
                }
                crate::slash::SkillScope::User => {
                    "No se encontró tu carpeta de usuario".to_string()
                }
            },
        };

        let toggle = Toggle::new("skill-user-scope", &t)
            .on(form.user_scope)
            .on_change({
                let this = me.clone();
                move |on, _window, cx| {
                    this.update(cx, |c, cx| {
                        if let Some(form) = &mut c.skill_form {
                            form.user_scope = on;
                        }
                        cx.notify();
                    });
                }
            });
        let scope_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .p(px(10.0))
            .rounded(px(Radius::CONTROL))
            .bg(c.surface_3)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_md))
                            .text_color(c.text)
                            .child("Guardar en mi usuario"),
                    )
                    .child(
                        div()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child(SharedString::from(if form.user_scope {
                                "~/.claude/skills (disponible en todos los proyectos)"
                            } else {
                                "El proyecto solo: .claude/skills"
                            })),
                    ),
            )
            .child(toggle);

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .text_color(c.text)
            .font_family(ty.ui_family)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(self.skill_label("Nombre"))
                    .child(self.skill_name.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(self.skill_label("Descripción"))
                    .child(self.skill_desc.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(self.skill_label("Instrucciones"))
                    .child(self.skill_body.clone()),
            )
            .child(scope_row)
            .child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(SharedString::from(format!("Se creará {target}"))),
            );
        if let Some(error) = &form.error {
            body = body.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(Radius::CONTROL))
                    .bg(c.surface_2)
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.error)
                    .child(error.clone()),
            );
        }

        let target_known = dir.is_some();
        let can_create = target_known && ready;
        let footer = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(
                GhostButton::new("skill-import", &t, "Importar SKILL.md…")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.import_skill(cx))),
            )
            .child(
                GhostButton::new("skill-cancel", &t, "Cancelar").on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.close_skill_dialog(cx)),
                ),
            )
            .child({
                let mut button = Button::primary("skill-create", &t, "Crear skill");
                if !can_create {
                    button = button.disabled(true);
                }
                button.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.create_skill(cx)))
            });

        let close = me;
        Some(
            Dialog::new("skill-dialog", &t)
                .open(true)
                .width(540.0)
                .title("Agregar skill")
                .description("Se guarda como SKILL.md y aparecerá en el menú «/» al instante.")
                .on_close(move |_window, cx| close.update(cx, |c, cx| c.close_skill_dialog(cx)))
                .child(body)
                .footer(footer)
                .into_any_element(),
        )
    }
}
