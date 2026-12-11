//! The Skills catalog of the composer: opened by the fixed "Ver todas las skills…" row of the `/`
//! palette. A searchable list of every skill (project, user, plugins) with its scope badge and the
//! actions "Usar", "Abrir SKILL.md" and "Copiar nombre". The list comes from the cached
//! [`crate::slash::SkillIndex`]: the dialog only filters it, it never scans the disk.

use super::*;

impl Composer {
    /// The Skills catalog dialog, when it is open.
    pub(super) fn catalog_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.catalog.as_ref()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let me = cx.entity();
        let entries = self.catalog_entries(cx);
        let total = crate::slash::index_for(self.state.project_root.as_deref())
            .entries()
            .len();
        let query = self.catalog_search.read(cx).text().to_string();

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .text_color(c.text)
            .font_family(ty.ui_family)
            .child(self.catalog_search.clone());

        let list: AnyElement = if total == 0 {
            div()
                .px(px(10.0))
                .py(px(10.0))
                .text_size(px(ty.ui_size_md))
                .text_color(c.muted)
                .child(
                    "Aún no hay skills: crea una con «+ Agregar skill…» en el menú «/».".to_string(),
                )
                .into_any_element()
        } else if entries.is_empty() {
            div()
                .px(px(10.0))
                .py(px(10.0))
                .text_size(px(ty.ui_size_md))
                .text_color(c.muted)
                .child(format!("Ninguna skill coincide con «{}».", query.trim()))
                .into_any_element()
        } else {
            div()
                .w_full()
                .flex()
                .flex_col()
                .children(entries.iter().map(|e| self.catalog_row(e, cx)))
                .into_any_element()
        };
        body = body.child(
            ScrollArea::new("skills-catalog-scroll", &t)
                .w_full()
                .max_h(px(420.0))
                .child(list),
        );
        if total > 0 {
            body = body.child(
                div()
                    .px(px(10.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(format!(
                        "{total} {} · {} mostradas",
                        if total == 1 { "skill" } else { "skills" },
                        entries.len()
                    ))),
            );
        }

        let footer = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(
                GhostButton::new("skills-catalog-add", &t, "Agregar skill…").on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.catalog = None;
                        this.open_skill_dialog(cx);
                    }),
                ),
            )
            .child(
                Button::primary("skills-catalog-close", &t, "Cerrar").on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.close_catalog_dialog(cx)),
                ),
            );

        let close = me;
        Some(
            Dialog::new("skills-catalog", &t)
                .open(true)
                .width(640.0)
                .title("Skills")
                .description("El proyecto, tu usuario y los plugins, en un solo sitio.")
                .on_close(move |_window, cx| close.update(cx, |c, cx| c.close_catalog_dialog(cx)))
                .child(body)
                .footer(footer)
                .into_any_element(),
        )
    }

    /// One row of the catalog: name, description, scope badge and the three actions.
    fn catalog_row(&self, entry: &crate::slash::SkillEntry, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let name = entry.name.clone();
        let description = entry.description.clone();
        let badge = entry.scope_badge();
        let use_name = name.clone();
        let open_path = entry.path.clone();
        let copy_name = name.clone();

        let label = div()
            .id(SharedString::from(format!("catalog-use-{name}")))
            .debug_selector({
                let id = format!("catalog-use-{name}");
                move || id
            })
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .cursor_pointer()
            .gap(px(2.0))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.use_skill(&use_name, cx);
            }))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_md))
                            .text_color(c.text)
                            .child(SharedString::from(name.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(6.0))
                            .bg(c.surface_3)
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(SharedString::from(badge)),
                    ),
            )
            .when(!description.trim().is_empty(), |d| {
                d.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(description)),
                )
            });

        div()
            .w_full()
            .min_w_0()
            .px(px(10.0))
            .py(px(7.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .rounded(px(Radius::PILL))
            .hover(move |s| s.bg(c.surface_3))
            .child(icon(Icon::Sparkle, 16.0, c.accent))
            .child(label)
            .child(
                IconButton::new(format!("catalog-open-{name}"), &t, Icon::Note)
                    .size(24.0)
                    .icon_size(13.0)
                    .tooltip("Abrir SKILL.md")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.open_skill_md(open_path.clone(), cx);
                    })),
            )
            .child(
                IconButton::new(format!("catalog-copy-{name}"), &t, Icon::Copy)
                    .size(24.0)
                    .icon_size(13.0)
                    .tooltip("Copiar nombre")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.copy_skill_name(&copy_name, cx);
                    })),
            )
            .into_any_element()
    }
}
