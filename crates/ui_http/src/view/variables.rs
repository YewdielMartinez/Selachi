use gpui::{
    AnyElement, App, ClickEvent, Context, FontWeight, IntoElement, ParentElement, SharedString,
    Styled, div, px,
};
use http_core::Var;
use panel_api::Icon;
use theme::{Radius, Theme};
use ui_kit::{Button, ButtonSize, IconButton, ScrollArea, TextField, TextFieldEvent};

use super::*;

/// One editable row of the "Variables" section.
pub(super) struct VarRow {
    key: gpui::Entity<TextField>,
    value: gpui::Entity<TextField>,
    secret: bool,
    revealed: bool,
}

impl HttpPanel {
    /// Rebuilds the editable rows of the "Variables" section from the loaded document.
    pub(super) fn rebuild_var_rows(&mut self, cx: &mut Context<Self>) {
        self.var_subs.clear();
        self.env_rows.clear();
        self.global_rows.clear();
        let Some(doc) = self.state.doc().cloned() else {
            return;
        };
        let theme = self.ctx.theme;
        let env_vars = self.state.env_vars();
        for var in env_vars {
            self.env_rows.push(Self::make_var_row(theme, &var, cx));
        }
        for var in &doc.http.globals {
            self.global_rows.push(Self::make_var_row(theme, var, cx));
        }
        self.subscribe_var_rows(cx);
    }

    fn make_var_row(theme: Theme, var: &Var, cx: &mut Context<Self>) -> VarRow {
        let secret = http_core::looks_secret(&var.name);
        VarRow {
            key: Self::variable_field(theme, &var.name, false, cx),
            value: Self::variable_field(theme, &var.value, secret, cx),
            secret,
            revealed: false,
        }
    }

    fn variable_field(
        theme: Theme,
        text: &str,
        secret: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<TextField> {
        let text = text.to_string();
        cx.new(move |cx| {
            let field = TextField::new(theme, cx).with_text(&text).font_size(11.0);
            if secret {
                field.password(true)
            } else {
                field
            }
        })
    }

    /// Subscribes every variable field: edits are written when the field loses focus or submits.
    fn subscribe_var_rows(&mut self, cx: &mut Context<Self>) {
        let env_fields: Vec<gpui::Entity<TextField>> = self
            .env_rows
            .iter()
            .flat_map(|row| [row.key.clone(), row.value.clone()])
            .collect();
        let global_fields: Vec<gpui::Entity<TextField>> = self
            .global_rows
            .iter()
            .flat_map(|row| [row.key.clone(), row.value.clone()])
            .collect();
        let mut subs = Vec::new();
        for field in env_fields {
            subs.push(cx.subscribe(&field, |this, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Blur | TextFieldEvent::Submit) {
                    this.persist_env(cx);
                }
            }));
        }
        for field in global_fields {
            subs.push(cx.subscribe(&field, |this, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Blur | TextFieldEvent::Submit) {
                    this.persist_globals(cx);
                }
            }));
        }
        self.var_subs = subs;
    }

    fn collect_vars(&self, rows: &[VarRow], cx: &App) -> Vec<Var> {
        rows.iter()
            .filter_map(|row| {
                let name = row.key.read(cx).text().trim().to_string();
                if name.is_empty() {
                    return None;
                }
                Some(Var {
                    name,
                    value: row.value.read(cx).text().to_string(),
                })
            })
            .collect()
    }

    /// Copies the current field values into the in-memory document (no disk write), so a run uses
    /// edits that have not blurred yet.
    pub(super) fn apply_edits_to_memory(&mut self, cx: &App) {
        let env_vars = self.collect_vars(&self.env_rows, cx);
        if let Some(env) = self.state.active_env().map(|env| env.name.clone()) {
            self.state.replace_env_vars(&env, env_vars);
        }
        let globals = self.collect_vars(&self.global_rows, cx);
        if !self.global_rows.is_empty() {
            self.state.replace_globals(globals);
        }
    }

    /// Writes the environment variables to the file the project already uses.
    fn persist_env(&mut self, cx: &mut Context<Self>) {
        let vars = self.collect_vars(&self.env_rows, cx);
        let Some(env) = self.state.active_env().cloned() else {
            return;
        };
        if env.source.is_none() {
            return;
        }
        match http_core::save_environment(&env, &vars) {
            Ok(()) => {
                let name = env.name.clone();
                self.state.replace_env_vars(&name, vars);
                self.state
                    .set_notice(Some(format!("Variables de «{name}» guardadas.")));
            }
            Err(error) => self.state.set_notice(Some(format!(
                "No se pudieron guardar las variables: {error}"
            ))),
        }
        cx.notify();
    }

    /// Writes the globals back to the `.http` file or to the Postman collection.
    fn persist_globals(&mut self, cx: &mut Context<Self>) {
        let vars = self.collect_vars(&self.global_rows, cx);
        let Some(doc) = self.state.doc().cloned() else {
            return;
        };
        if doc.scratch {
            // A chat draft has no file to write back to: keep the edits in memory only.
            self.state.replace_globals(vars);
            return;
        }
        let result = if doc.postman {
            http_core::save_collection_variables(&doc.path, &vars)
        } else {
            match std::fs::read_to_string(&doc.path) {
                Ok(text) => std::fs::write(&doc.path, http_core::rewrite_globals(&text, &vars)),
                Err(error) => Err(error),
            }
        };
        match result {
            Ok(()) => {
                self.state.replace_globals(vars);
                self.state
                    .set_notice(Some("Variables globales guardadas.".to_string()));
            }
            Err(error) => self.state.set_notice(Some(format!(
                "No se pudieron guardar las variables globales: {error}"
            ))),
        }
        cx.notify();
    }

    fn add_var(&mut self, global: bool, cx: &mut Context<Self>) {
        let theme = self.ctx.theme;
        let row = Self::make_var_row(
            theme,
            &Var {
                name: String::new(),
                value: String::new(),
            },
            cx,
        );
        if global {
            self.global_rows.push(row);
        } else {
            self.env_rows.push(row);
        }
        self.subscribe_var_rows(cx);
        cx.notify();
    }

    fn delete_var(&mut self, global: bool, index: usize, cx: &mut Context<Self>) {
        {
            let rows = if global {
                &mut self.global_rows
            } else {
                &mut self.env_rows
            };
            if index < rows.len() {
                rows.remove(index);
            }
        }
        self.subscribe_var_rows(cx);
        if global {
            self.persist_globals(cx);
        } else {
            self.persist_env(cx);
        }
        cx.notify();
    }

    fn toggle_reveal(&mut self, global: bool, index: usize, cx: &mut Context<Self>) {
        let rows = if global {
            &mut self.global_rows
        } else {
            &mut self.env_rows
        };
        let Some(row) = rows.get_mut(index) else {
            return;
        };
        if !row.secret {
            return;
        }
        row.revealed = !row.revealed;
        let revealed = row.revealed;
        row.value
            .update(cx, |field, cx| field.set_password(!revealed, cx));
        cx.notify();
    }

    fn variable_row(
        &self,
        theme: &Theme,
        global: bool,
        index: usize,
        row: &VarRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let prefix = if global { "global" } else { "env" };
        let mut line = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .min_w(px(0.))
            .child(
                div()
                    .w(px(110.))
                    .flex_none()
                    .child(row.key.clone()),
            )
            .child(div().flex_1().min_w(px(0.)).child(row.value.clone()));
        if row.secret {
            let label = if row.revealed { "Ocultar" } else { "Ver" };
            line = line.child(
                Button::ghost(
                    SharedString::from(format!("var-{prefix}-reveal-{index}")),
                    theme,
                    label,
                )
                .size(ButtonSize::Sm)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.toggle_reveal(global, index, cx);
                })),
            );
        }
        line = line.child(
            IconButton::new(
                SharedString::from(format!("var-{prefix}-del-{index}")),
                theme,
                Icon::Trash,
            )
            .size(24.0)
            .icon_size(12.0)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.delete_var(global, index, cx);
            })),
        );
        line.into_any_element()
    }

    fn variables_group(
        &self,
        theme: &Theme,
        title: String,
        global: bool,
        rows: &[VarRow],
        can_add: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let id = if global {
            "http-vars-global"
        } else {
            "http-vars-env"
        };
        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .min_w(px(0.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(title),
            );
        if can_add {
            header = header.child(
                Button::ghost(
                    SharedString::from(format!("{id}-add")),
                    theme,
                    "Añadir",
                )
                .size(ButtonSize::Sm)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.add_var(global, cx);
                })),
            );
        }
        let body: AnyElement = if rows.is_empty() {
            div()
                .px(px(4.))
                .py(px(2.))
                .text_size(px(ty.ui_size_xs))
                .text_color(c.muted)
                .child(if global {
                    "Sin variables globales."
                } else {
                    "Sin variables en este entorno."
                })
                .into_any_element()
        } else {
            let items = rows
                .iter()
                .enumerate()
                .map(|(index, row)| self.variable_row(theme, global, index, row, cx));
            ScrollArea::new(id, theme)
                .flex_col()
                .gap(px(2.))
                .max_h(px(130.))
                .children(items)
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(header)
            .child(body)
            .into_any_element()
    }

    /// The "Variables" section: the active environment plus the document globals, editable inline.
    pub(super) fn variables_section(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.state.doc().is_none() {
            return div().into_any_element();
        }
        let c = theme.colors;
        let ty = theme.typography;
        let env_label = self
            .state
            .active_env()
            .map(|env| env.name.clone())
            .unwrap_or_else(|| "sin entorno".to_string());
        let can_add_env = self
            .state
            .active_env()
            .is_some_and(|env| env.source.is_some());
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(6.))
            .rounded(px(Radius::CONTROL))
            .bg(c.surface_1)
            .border_1()
            .border_color(c.outline_soft)
            .child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child("Variables"),
            )
            .child(self.variables_group(
                theme,
                format!("Entorno · {env_label}"),
                false,
                &self.env_rows,
                can_add_env,
                cx,
            ))
            .child(self.variables_group(
                theme,
                "Globales".to_string(),
                true,
                &self.global_rows,
                true,
                cx,
            ))
            .into_any_element()
    }
}
