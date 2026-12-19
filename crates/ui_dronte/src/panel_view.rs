//! Painting half of the «Base de datos» panel: rows of the virtualized tree, the mention card,
//! the empty state and the panel body. Kept apart from the state machine in `view.rs`.

use dronte_link::ContextEnvironment;
use gpui::{
    AnyElement, ClickEvent, Context, Empty, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::*, px,
};
use theme::{Radius, tokens};
use ui_kit::{
    Button, ButtonSize, EmptyState, Icon, IconButton, Pill, Spinner, Tooltip, VirtualList, icon,
};

use crate::model::TreeRow;
use crate::view::{CardState, DrontePanel, LoadState, ROW_H};

impl DrontePanel {
    fn row_el(&self, row: TreeRow, ix: usize, entity: &Entity<Self>) -> AnyElement {
        let t = self.ctx.theme;
        let c = t.colors;
        let ty = t.typography;
        let e = entity.clone();
        match row {
            TreeRow::Connection {
                label,
                engine,
                environment,
                expanded,
                linked,
                tables,
            } => {
                let env_note = match environment {
                    ContextEnvironment::Local => "local",
                    ContextEnvironment::Testing => "testing",
                    ContextEnvironment::Production => "producción",
                    ContextEnvironment::Unset => "",
                };
                let _ = (engine, environment, env_note, tables);
                let mut d = div()
                    .id(("dronte-row", ix))
                    .debug_selector(move || format!("dronte-row-{ix}"))
                    .w_full()
                    .h(px(ROW_H))
                    .pl(px(4.0))
                    .pr(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(Radius::CONTROL))
                    .text_size(px(ty.ui_size_sm))
                    .cursor_pointer()
                    .hover(move |s| s.bg(c.surface_2))
                    .on_click(move |ev: &ClickEvent, _, cx| {
                        let e = e.clone();
                        e.update(cx, |panel, cx| panel.on_row_click(ix, ev.click_count(), cx));
                    })
                    .child(icon(
                        if expanded {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        },
                        12.0,
                        c.muted,
                    ))
                    .child(icon(
                        Icon::Grid,
                        14.0,
                        if linked { c.accent } else { c.muted },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .font_weight(if linked {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(c.text)
                            .child(SharedString::from(label)),
                    );
                if linked {
                    d = d.child(Pill::compact(format!("dronte-linked-{ix}"), &t).label("Proyecto"));
                }
                d.into_any_element()
            }
            TreeRow::Database {
                connection,
                name,
                expanded,
                tables,
            } => {
                let _ = connection;
                let table_count = tables;
                div()
                    .id(("dronte-row", ix))
                    .debug_selector(move || format!("dronte-row-{ix}"))
                    .w_full()
                    .h(px(ROW_H))
                    .pl(px(16.0))
                    .pr(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(Radius::CONTROL))
                    .text_size(px(ty.ui_size_sm))
                    .cursor_pointer()
                    .hover(move |s| s.bg(c.surface_2))
                    .on_click(move |ev: &ClickEvent, _, cx| {
                        let e = e.clone();
                        e.update(cx, |panel, cx| panel.on_row_click(ix, ev.click_count(), cx));
                    })
                    .child(icon(
                        if expanded {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        },
                        12.0,
                        c.muted,
                    ))
                    .child(icon(Icon::Folder, 14.0, c.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_color(c.text)
                            .child(SharedString::from(name)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(c.outline)
                            .text_size(px(ty.ui_size_xs))
                            .child(SharedString::from(format!("{table_count}"))),
                    )
                    .into_any_element()
            }
            TreeRow::Table { table } => {
                let name = table.table.clone();
                let drag = self.drag_payload(&name);
                let kind = if table.is_view() { "vista" } else { "tabla" };
                div()
                    .id(("dronte-row", ix))
                    .debug_selector(move || format!("dronte-row-{ix}"))
                    .w_full()
                    .h(px(ROW_H))
                    .pl(px(30.0))
                    .pr(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(Radius::CONTROL))
                    .text_size(px(ty.ui_size_sm))
                    .cursor_pointer()
                    .hover(move |s| s.bg(c.surface_2))
                    .tooltip(Tooltip::text(
                        &t,
                        format!(
                            "{kind} · {} · {name}\nClic: tarjeta · doble clic: abrir en Dronte",
                            table.connection
                        ),
                    ))
                    .on_click(move |ev: &ClickEvent, _, cx| {
                        let e = e.clone();
                        e.update(cx, |panel, cx| panel.on_row_click(ix, ev.click_count(), cx));
                    })
                    .on_drag(drag, |_, _, _, cx| cx.new(|_| DragGhost))
                    .child(icon(Icon::Grid, 14.0, c.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_color(c.text)
                            .child(SharedString::from(name)),
                    )
                    .into_any_element()
            }
        }
    }
}

/// Invisible drag preview: the composer reads `ui_chat::DraggedTable`; the ghost adds no chrome.
struct DragGhost;

impl Render for DragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl DrontePanel {
    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.ctx.theme;
        let refresh = {
            let e = cx.entity();
            IconButton::new("dronte-refresh", &t, Icon::History)
                .size(26.0)
                .tooltip("Refrescar el esquema de Dronte")
                .on_click(move |_, _, cx| {
                    e.update(cx, |panel, cx| panel.load(cx));
                })
        };
        div()
            .flex_none()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(tokens::space::S2))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.colors.text)
                    .child("Base de datos"),
            )
            .child(refresh)
            .into_any_element()
    }

    fn card_el(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = self.ctx.theme;
        let c = t.colors;
        let ty = t.typography;
        let e = cx.entity();
        let body = match &self.card {
            CardState::None => return None,
            CardState::Loading(table) => div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(Spinner::new(c.accent))
                .child(SharedString::from(format!(
                    "Consultando {}…",
                    table.label()
                )))
                .into_any_element(),
            CardState::Failed(table, message) => div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.text)
                        .text_size(px(ty.ui_size_sm))
                        .child(SharedString::from(table.label())),
                )
                .child(
                    div()
                        .text_color(c.muted)
                        .text_size(px(ty.ui_size_xs))
                        .child(message.clone()),
                )
                .into_any_element(),
            CardState::Ready(table, card) => {
                let open_table = table.clone();
                let denied = card.status.as_deref() == Some(dronte_link::mention_status::DENIED);
                let not_found =
                    card.status.as_deref() == Some(dronte_link::mention_status::NOT_FOUND);
                let detail = if not_found {
                    Some("No está en la caché local de Dronte.".to_string())
                } else {
                    card.detail.clone()
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(icon(
                                Icon::Grid,
                                14.0,
                                if denied { c.outline } else { c.accent },
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if denied { c.muted } else { c.text })
                                    .text_size(px(ty.ui_size_sm))
                                    .child(SharedString::from(card.title.clone())),
                            ),
                    )
                    .when_some(card.subtitle.clone(), |d, subtitle| {
                        d.child(
                            div()
                                .text_size(px(ty.ui_size_xs))
                                .text_color(c.muted)
                                .child(SharedString::from(subtitle)),
                        )
                    })
                    .when_some(detail, |d, text| {
                        d.child(
                            div()
                                .text_size(px(ty.ui_size_xs))
                                .text_color(if denied { c.outline } else { c.muted })
                                .child(SharedString::from(text)),
                        )
                    })
                    .child(
                        div().pt(px(4.0)).flex().child(
                            Button::ghost("dronte-card-open", &t, "Abrir en Dronte")
                                .size(ButtonSize::Sm)
                                .disabled(!self.backend.present())
                                .tooltip(if self.backend.present() {
                                    "Abrir SELECT * FROM la tabla en Dronte (sin ejecutarlo)"
                                } else {
                                    "Abre Dronte para usar esto"
                                })
                                .on_click(move |_, _, cx| {
                                    let table = open_table.clone();
                                    e.update(cx, |panel, cx| panel.open_table(&table, cx));
                                }),
                        ),
                    )
                    .into_any_element()
            }
        };
        Some(
            div()
                .id("dronte-card")
                .debug_selector(|| "dronte-card".to_string())
                .flex_none()
                .w_full()
                .p(px(10.0))
                .rounded(px(Radius::CONTROL))
                .bg(c.surface_1)
                .border_1()
                .border_color(c.outline_soft)
                .child(body)
                .into_any_element(),
        )
    }

    fn body_el(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.ctx.theme;
        let c = t.colors;
        let ty = t.typography;
        match &self.state {
            LoadState::Loading => div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(Spinner::new(c.accent))
                .child("Leyendo el esquema de Dronte…")
                .into_any_element(),
            LoadState::Absent => {
                let e = cx.entity();
                let has_exe = self.backend.exe_path().is_some();
                let open = Button::ghost("dronte-open-app", &self.ctx.theme, "Abrir Dronte")
                    .size(ButtonSize::Sm)
                    .disabled(!has_exe)
                    .tooltip(if has_exe {
                        "Abrir dronte.exe"
                    } else {
                        "No se encontró dronte.exe; indica la ruta en Ajustes"
                    })
                    .on_click(move |_, _, cx| e.update(cx, |panel, cx| panel.open_app(cx)));
                div()
                    .flex_1()
                    .min_h_0()
                    .debug_selector(|| "dronte-empty".to_string())
                    .child(
                        EmptyState::new(&t, "Abre Dronte para ver tus bases")
                            .icon(Icon::Grid)
                            .body("Selachi pide el esquema a Dronte cuando lo abres o pulsas Refrescar; nunca sondea en segundo plano.")
                            .action(open),
                    )
                    .into_any_element()
            }
            LoadState::Error(message) => div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(8.0))
                .text_size(px(ty.ui_size_sm))
                .text_color(c.error)
                .child(message.clone())
                .into_any_element(),
            LoadState::Ready(_) => {
                if self.visible.is_empty() {
                    let text = if self.query.trim().is_empty() {
                        "Dronte no devolvió conexiones compartidas."
                    } else {
                        "Ninguna tabla coincide con la búsqueda."
                    };
                    return div()
                        .flex_1()
                        .min_h_0()
                        .p(px(8.0))
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(text)
                        .into_any_element();
                }
                let rows = self.visible.clone();
                let count = rows.len();
                let entity = cx.entity();
                let theme = self.ctx.theme;
                VirtualList::new("dronte-tree", count, ROW_H, move |range, _, cx| {
                    range
                        .map(|ix| {
                            let panel = entity.read(cx);
                            panel.row_el(rows[ix].clone(), ix, &entity)
                        })
                        .collect()
                })
                .theme(&theme)
                .flex_1()
                .min_h_0()
                .w_full()
                .into_any_element()
            }
        }
    }
}

impl Render for DrontePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.ctx.theme;
        let notice = self.notice.clone().map(|n| {
            div()
                .flex_none()
                .text_size(px(t.typography.ui_size_xs))
                .text_color(t.colors.muted)
                .child(n)
        });
        div()
            .id("dronte-panel")
            .debug_selector(|| "dronte-panel".to_string())
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(tokens::space::S2))
            .p(px(tokens::space::S3))
            .rounded(px(Radius::CONTROL))
            .child(self.header(cx))
            .child(div().flex_none().child(self.search.clone()))
            .child(self.body_el(cx))
            .children(self.card_el(cx))
            .children(notice)
    }
}
