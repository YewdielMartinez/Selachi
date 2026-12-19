//! The MCP panel: a search box, one card per configured server (source, transport, status) and,
//! when expanded, the tools it exposes with their parameters and a copy button.

use std::cell::RefCell;
use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{
    AnyElement, AnyView, App, ClickEvent, ClipboardItem, Context, Entity, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use mcp_svc::{Inspection, McpServer, ToolInfo};
use panel_api::{Icon, PanelCtx, PanelId, PanelProvider, PanelZone, WidthClass};
use theme::{Radius, Theme};
use ui_kit::{
    Button, ButtonSize, IconButton, ScrollArea, Spinner, TextField, TextFieldEvent, Toggle,
    WireFill, WireRect, Wireframe, icon,
};

use crate::model::{McpModel, Status};

/// Panel id stored in `layout.*_panel`.
pub const PANEL_ID: &str = "mcp";

/// Registers as `mcp`. The model lives as long as the provider, so the session's inspection cache
/// survives a rebuild of the view.
pub struct McpPanelProvider {
    model: RefCell<Option<Entity<McpModel>>>,
}

impl Default for McpPanelProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl McpPanelProvider {
    pub fn new() -> Self {
        Self {
            model: RefCell::new(None),
        }
    }

    fn model(&self, cx: &mut App) -> Entity<McpModel> {
        let existing = self.model.borrow().clone();
        if let Some(model) = existing {
            return model;
        }
        let model = cx.new(|_| McpModel::new());
        *self.model.borrow_mut() = Some(model.clone());
        model
    }
}

impl PanelProvider for McpPanelProvider {
    fn id(&self) -> PanelId {
        PanelId::new(PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "MCP".into()
    }

    fn icon(&self) -> Icon {
        Icon::Plugin
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[
            PanelZone::Right,
            PanelZone::Sidebar,
            PanelZone::Main,
            PanelZone::Bottom,
        ]
    }

    fn build(&self, ctx: PanelCtx, _window: &mut Window, cx: &mut App) -> AnyView {
        let model = self.model(cx);
        cx.new(|cx| McpPanel::new(ctx, model, cx)).into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Ok(panel) = view.clone().downcast::<McpPanel>() else {
            return false;
        };
        panel.update(cx, |panel, cx| panel.retarget(ctx.clone(), cx));
        true
    }
}

/// 1-bit thumbnail for the layout panel: two server rows and an expanded tool list.
pub fn thumbnail(theme: &Theme) -> Wireframe {
    use WireFill::{Dither, Outline, Solid};
    let rect = WireRect::new;
    Wireframe::new(theme).rects([
        rect(1, 1, 9, 2, Solid),
        rect(11, 1, 5, 2, Outline),
        rect(1, 4, 20, 4, Outline),
        rect(3, 5, 8, 1, Solid),
        rect(1, 9, 20, 4, Outline),
        rect(3, 10, 10, 1, Solid),
        rect(4, 11, 7, 1, Dither),
        rect(1, 14, 20, 5, Outline),
        rect(3, 15, 9, 1, Solid),
        rect(3, 17, 14, 1, Dither),
    ])
}

/// The project a panel context points at: its root, or the working directory.
fn project_root(ctx: &PanelCtx) -> Option<PathBuf> {
    ctx.project_root.clone().or_else(|| ctx.cwd.clone())
}

pub struct McpPanel {
    pub(crate) ctx: PanelCtx,
    pub(crate) model: Entity<McpModel>,
    pub(crate) search: Entity<TextField>,
    _search_changed: Subscription,
    _model_changed: Subscription,
}

impl McpPanel {
    pub fn new(ctx: PanelCtx, model: Entity<McpModel>, cx: &mut Context<Self>) -> Self {
        let theme = ctx.theme;
        let search = cx.new(|cx| {
            TextField::new(theme, cx)
                .placeholder("Buscar servidor o herramienta")
                .font_size(theme.typography.ui_size_sm)
        });
        let search_changed = cx.subscribe(&search, |this, field, event: &TextFieldEvent, cx| {
            if matches!(event, TextFieldEvent::Changed) {
                let text = field.read(cx).text().to_string();
                this.model.update(cx, |model, cx| {
                    model.set_query(text);
                    cx.notify();
                });
            }
        });
        let model_changed = cx.observe(&model, |_, _, cx| cx.notify());
        let paths = McpModel::paths_for(project_root(&ctx));
        model.update(cx, |model, cx| model.ensure_discovery(paths, cx));
        Self {
            ctx,
            model,
            search,
            _search_changed: search_changed,
            _model_changed: model_changed,
        }
    }

    fn retarget(&mut self, ctx: PanelCtx, cx: &mut Context<Self>) {
        let old_root = project_root(&self.ctx);
        let new_root = project_root(&ctx);
        let theme_changed = self.ctx.theme != ctx.theme;
        self.ctx = ctx;
        if theme_changed {
            let theme = self.ctx.theme;
            self.search
                .update(cx, |field, cx| field.set_theme(theme, cx));
        }
        if old_root != new_root {
            let paths = McpModel::paths_for(new_root);
            self.model.update(cx, |model, cx| model.refresh(paths, cx));
        }
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let paths = McpModel::paths_for(project_root(&self.ctx));
        self.model.update(cx, |model, cx| model.refresh(paths, cx));
    }

    fn header(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let project = project_root(&self.ctx)
            .and_then(|root| {
                root.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "Sin proyecto".to_string());
        let discovering = self.model.read(cx).is_discovering();
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .min_w(px(0.0))
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_md))
                            .font_weight(FontWeight::MEDIUM)
                            .child("MCP"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(project),
                    )
                    .child(
                        Button::tonal("mcp-refresh", theme, "Actualizar")
                            .size(ButtonSize::Sm)
                            .disabled(discovering)
                            .tooltip("Vuelve a leer la configuración y repite las inspecciones")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(Icon::Search, 12.0, c.muted))
                    .child(div().flex_1().min_w(px(0.0)).child(self.search.clone())),
            )
            .into_any_element()
    }

    fn empty(&self, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let c = theme.colors;
        let text = if self.model.read(cx).is_discovering() {
            "Leyendo la configuración de MCP…"
        } else {
            "No se encontró configuración MCP en este proyecto, ~/.claude.json, ~/.codex/config.toml, \
             ~/.config/opencode/opencode.json ni ~/.gemini/settings.json."
        };
        div()
            .py(px(16.0))
            .text_size(px(theme.typography.ui_size_sm))
            .text_color(c.muted)
            .child(text)
            .into_any_element()
    }

    fn status_chip(&self, theme: &Theme, status: &Status) -> AnyElement {
        let c = theme.colors;
        let color = match status {
            Status::Uninspected => c.muted,
            Status::Loading => c.info,
            Status::Ok(_) => c.success,
            Status::Error(_) => c.error,
            Status::RequiresLogin(_) => c.warning,
        };
        div()
            .flex_none()
            .whitespace_nowrap()
            .px(px(6.0))
            .py(px(1.0))
            .rounded(px(Radius::CHIP))
            .bg(c.surface_3)
            .text_size(px(theme.typography.ui_size_xs))
            .text_color(color)
            .child(status.label())
            .into_any_element()
    }

    fn meta_line(
        &self,
        theme: &Theme,
        label: &'static str,
        value: impl Into<SharedString>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_row()
            .gap(px(6.0))
            .text_size(px(theme.typography.ui_size_xs))
            .child(
                div()
                    .flex_none()
                    .text_color(theme.colors.muted)
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .whitespace_normal()
                    .child(value.into()),
            )
            .into_any_element()
    }

    fn detail_lines(&self, theme: &Theme, server: &McpServer) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let project = server
            .source
            .project
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "global".to_string());
        let mut column = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(self.meta_line(
                theme,
                "Origen",
                format!(
                    "{} · {} · {project}",
                    server.source.agent.label(),
                    server.source.file.display()
                ),
            ))
            .child(self.meta_line(theme, "Transporte", server.transport.summary()));
        if !server.env_keys.is_empty() {
            column = column.child(self.meta_line(theme, "Variables", server.env_keys.join(", ")));
        }
        if !server.header_keys.is_empty() {
            column =
                column.child(self.meta_line(theme, "Cabeceras", server.header_keys.join(", ")));
        }
        column
            .child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(
                        "Solo se muestran los nombres; los valores nunca se leen en la interfaz.",
                    ),
            )
            .into_any_element()
    }

    fn tool_row(&self, theme: &Theme, key: &str, tool: &ToolInfo) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let name = tool.name.clone();
        let copy_id = format!("mcp-copy-{key}-{}", tool.name);
        let copy = IconButton::new(copy_id, theme, Icon::Copy)
            .size(20.0)
            .tooltip("Copiar nombre")
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
            });
        let mut row = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .py(px(4.0))
            .border_b_1()
            .border_color(c.outline_soft)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(Icon::Bolt, 12.0, c.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .font_family(ty.mono_family)
                            .text_size(px(ty.ui_size_sm))
                            .child(tool.name.clone()),
                    )
                    .child(copy),
            );
        if let Some(description) = &tool.description {
            row = row.child(
                div()
                    .pl(px(18.0))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .whitespace_normal()
                    .child(description.clone()),
            );
        }
        for param in &tool.params {
            let required = if param.required {
                " · obligatorio"
            } else {
                ""
            };
            row = row.child(
                div()
                    .pl(px(18.0))
                    .font_family(ty.mono_family)
                    .text_size(px(ty.ui_size_xs))
                    .text_color(if param.required { c.text } else { c.muted })
                    .child(format!("{}: {}{required}", param.name, param.type_name)),
            );
        }
        row.into_any_element()
    }

    fn inspection(&self, theme: &Theme, key: &str, inspection: &Inspection) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let mut body = div().flex().flex_col().gap(px(2.0));
        if inspection.tools.is_empty() {
            body = body.child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child("El servidor no expone herramientas."),
            );
        } else {
            let label = format!(
                "{} {}",
                inspection.tools.len(),
                if inspection.tools.len() == 1 {
                    "herramienta"
                } else {
                    "herramientas"
                }
            );
            body = body.child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(label),
            );
            for tool in &inspection.tools {
                body = body.child(self.tool_row(theme, key, tool));
            }
        }
        if !inspection.prompts.is_empty() || !inspection.resources.is_empty() {
            body = body.child(
                div()
                    .pt(px(4.0))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .whitespace_normal()
                    .child(format!(
                        "{} · {} · {}",
                        format_count(inspection.prompts.len(), "prompt", "prompts"),
                        format_count(inspection.resources.len(), "recurso", "recursos"),
                        inspection
                            .prompts
                            .iter()
                            .chain(inspection.resources.iter())
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
            );
        }
        body.into_any_element()
    }

    fn body(
        &self,
        theme: &Theme,
        server: &McpServer,
        key: &str,
        status: &Status,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .pl(px(18.0))
            .pr(px(4.0))
            .pb(px(8.0))
            .child(self.detail_lines(theme, server));

        match status {
            Status::Uninspected => {
                body = body.child(
                    div()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child("Sin inspeccionar."),
                );
            }
            Status::Loading => {
                body = body.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(Spinner::new(c.accent))
                        .child(
                            div()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.muted)
                                .child("Inspeccionando…"),
                        ),
                );
            }
            Status::Error(message) | Status::RequiresLogin(message) => {
                let color = if matches!(status, Status::RequiresLogin(_)) {
                    c.warning
                } else {
                    c.error
                };
                body = body.child(
                    div()
                        .whitespace_normal()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(color)
                        .child(message.clone()),
                );
            }
            Status::Ok(inspection) => {
                body = body.child(self.inspection(theme, key, inspection));
            }
        }

        let key = key.to_string();
        let retry_label = match status {
            Status::Uninspected | Status::Loading => "Inspeccionar",
            _ => "Reinspeccionar",
        };
        body.child(
            Button::tonal(format!("mcp-inspect-{key}"), theme, retry_label)
                .size(ButtonSize::Sm)
                .disabled(matches!(status, Status::Loading))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.model.update(cx, |model, cx| model.reinspect(&key, cx));
                })),
        )
        .into_any_element()
    }

    fn server_row(
        &self,
        theme: &Theme,
        server: &McpServer,
        status: &Status,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let key = server.key();
        let row_id = format!("mcp-server-{key}");
        let row_selector = row_id.clone();
        let toggle_key = key.clone();
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .py(px(6.0))
            .cursor_pointer()
            .hover(|style| style.bg(c.surface_2))
            .id(SharedString::from(format!("mcp-header-{key}")))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.model.update(cx, |model, cx| {
                    model.toggle_expanded(&toggle_key, cx);
                });
            }))
            .child(icon(
                if expanded {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                12.0,
                c.muted,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_md))
                    .child(server.name.clone()),
            )
            .when_some(server.managed, |row, managed| {
                let model = self.model.clone();
                let kind = managed.kind;
                let toggle_id = format!("mcp-managed-toggle-{key}");
                let toggle_selector = toggle_id.clone();
                row.child(
                    div()
                        .flex_none()
                        .id(SharedString::from(toggle_id))
                        .debug_selector(move || toggle_selector)
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            Toggle::new(format!("mcp-toggle-{key}"), theme)
                                .on(managed.enabled)
                                .on_change(move |on, _, cx| {
                                    model.update(cx, |model, cx| {
                                        model.set_managed_enabled(kind, on, cx)
                                    });
                                }),
                        ),
                )
            })
            .when(server.managed.is_none(), |row| {
                row.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(Radius::CHIP))
                        .bg(c.surface_3)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(server.transport.label()),
                )
            })
            .when(server.managed.is_none(), |row| {
                row.child(self.status_chip(theme, status))
            });

        let body = self.body(theme, server, &key, status, cx);
        div()
            .id(SharedString::from(row_id))
            .debug_selector(move || row_selector)
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(c.outline_soft)
            .child(header)
            .when(expanded, |column| column.child(body))
            .into_any_element()
    }
}

fn format_count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl Render for McpPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let compact = self.ctx.width_class == WidthClass::Compact;
        let pad = if compact { 12.0 } else { 16.0 };

        let (discovering, discovered, query, total, rows) = {
            let model = self.model.read(cx);
            let rows: Vec<(McpServer, std::rc::Rc<Status>, bool)> = model
                .visible()
                .into_iter()
                .cloned()
                .map(|server| {
                    let key = server.key();
                    let status = model.status_rc(&key);
                    let expanded = model.is_expanded(&key);
                    (server, status, expanded)
                })
                .collect();
            (
                model.is_discovering(),
                model.is_discovered(),
                model.query().to_string(),
                model.servers().len(),
                rows,
            )
        };

        let mut list = div().flex().flex_col();
        for (server, status, expanded) in &rows {
            list = list.child(self.server_row(&theme, server, status, *expanded, cx));
        }

        let body: AnyElement = if rows.is_empty() {
            if discovered && !query.trim().is_empty() {
                div()
                    .py(px(16.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child("Ningún servidor coincide con la búsqueda.")
                    .into_any_element()
            } else if !discovered && discovering {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .py(px(16.0))
                    .child(Spinner::new(c.accent))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child("Leyendo la configuración de MCP…"),
                    )
                    .into_any_element()
            } else {
                self.empty(&theme, cx)
            }
        } else {
            ScrollArea::new("mcp-list", &theme)
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .child(list)
                .into_any_element()
        };

        let summary = if total == 0 {
            String::new()
        } else if query.trim().is_empty() {
            format_count(total, "servidor", "servidores")
        } else {
            format!("{} de {total} servidores", rows.len())
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(pad))
            .font_family(ty.ui_family)
            .text_color(c.text)
            .child(self.header(&theme, cx))
            .child(div().flex_1().min_h(px(0.0)).flex().flex_col().child(body))
            .child(
                div()
                    .flex_none()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(summary),
            )
    }
}
