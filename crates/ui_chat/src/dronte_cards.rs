//! Cards the Dronte hooks paint inside a chat: the «Desde Dronte» header label, the entity check
//! report (`check_entity`), and the `@diagrama:tabla` SVG card with its zoom viewer. Kept apart
//! from `dronte.rs` (types and pure helpers) so no file grows past the size budget.

use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, Hsla, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, SharedString, Styled, div, img, prelude::*, px,
};
use theme::Radius;
use ui_kit::{Button, ButtonSize, Icon, IconButton, Pill, icon};

use crate::chat_view::ChatView;
use crate::dronte::{DronteDiagram, DronteReport, dronte_origin_label, issue_kind_label, present};

impl ChatView {
    /// Marks the chat as created by Dronte's `new_chat`: its header shows «Desde Dronte» (plus
    /// the linked connection alias when known).
    pub fn set_dronte_origin(&mut self, alias: Option<String>, cx: &mut Context<Self>) {
        self.dronte_origin = Some(SharedString::from(dronte_origin_label(alias.as_deref())));
        cx.notify();
    }

    /// Header label of a chat created by Dronte (`None` for any other chat).
    pub fn dronte_origin(&self) -> Option<&str> {
        self.dronte_origin.as_ref().map(|s| s.as_ref())
    }

    pub(crate) fn dronte_origin_chip(&self) -> Option<AnyElement> {
        let text = self.dronte_origin.clone()?;
        let t = self.theme;
        Some(
            div()
                .debug_selector(|| "dronte-origin".to_string())
                .flex_none()
                .child(
                    Pill::compact("dronte-origin-pill", &t)
                        .icon(Icon::Grid)
                        .label(text),
                )
                .into_any_element(),
        )
    }

    /// Shows the `entity_report` of «Comprobar contra la base (Dronte)» as a card above the
    /// composer.
    pub fn set_dronte_report(&mut self, report: DronteReport, cx: &mut Context<Self>) {
        self.dronte_report = Some(report);
        cx.notify();
    }

    pub fn dronte_report(&self) -> Option<&DronteReport> {
        self.dronte_report.as_ref()
    }

    pub(crate) fn dronte_report_card(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let report = self.dronte_report.clone()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let clean = report.matches();
        let mut rows: Vec<AnyElement> = report
            .issues
            .iter()
            .map(|issue| {
                let tone = if issue.kind == "missing_in_db" || issue.kind == "type_mismatch" {
                    c.warning
                } else {
                    c.text
                };
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .gap(px(6.0))
                    .text_size(px(ty.ui_size_sm))
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tone)
                            .child(SharedString::from(issue_kind_label(&issue.kind))),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(ty.mono_family)
                            .text_color(c.accent)
                            .child(SharedString::from(issue.field.clone())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(c.muted)
                            .child(SharedString::from(issue.detail.clone())),
                    )
                    .into_any_element()
            })
            .collect();
        if clean {
            rows.push(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child(SharedString::from(format!("Coincide con {}", report.table)))
                    .into_any_element(),
            );
        }
        let send_report = report.clone();
        let send = Button::ghost("dronte-report-send", &t, "Enviar al borrador")
            .size(ButtonSize::Sm)
            .tooltip("Poner el informe en el borrador del chat (no lo envía)")
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let text = send_report.to_markdown();
                this.composer
                    .update(cx, |composer, cx| composer.insert_draft_block(&text, cx));
                cx.notify();
            }));
        let close = IconButton::new("dronte-report-close", &t, Icon::Close)
            .size(22.0)
            .icon_size(10.0)
            .tooltip("Cerrar el informe")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.dronte_report = None;
                cx.notify();
            }));
        Some(
            div()
                .id("dronte-report")
                .debug_selector(|| "dronte-report".to_string())
                .w_full()
                .min_w(px(0.0))
                .my(px(6.0))
                .p(px(12.0))
                .rounded(px(Radius::MD))
                .bg(c.surface_1)
                .border_1()
                .border_color(c.outline_soft)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(Icon::Grid, 14.0, c.accent))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.text)
                                .child(report.headline()),
                        )
                        .child(close),
                )
                .children(rows)
                .child(div().flex().flex_row().justify_end().child(send))
                .into_any_element(),
        )
    }

    /// Shows a diagram card (`@diagrama:tabla`) rendered from its SVG file.
    pub fn set_dronte_diagram(&mut self, diagram: DronteDiagram, cx: &mut Context<Self>) {
        self.dronte_diagram = Some(diagram);
        self.diagram_zoom = None;
        cx.notify();
    }

    pub fn dronte_diagram(&self) -> Option<&DronteDiagram> {
        self.dronte_diagram.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn diagram_viewer_open(&self) -> bool {
        self.diagram_zoom.is_some()
    }

    pub(crate) fn dronte_diagram_card(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let diagram = self.dronte_diagram.clone()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let has_svg = diagram.svg_path.is_file();
        let image: AnyElement = if has_svg {
            div()
                .id("dronte-diagram-image")
                .debug_selector(|| "dronte-diagram-image".to_string())
                .max_w(px(480.0))
                .max_h(px(320.0))
                .overflow_hidden()
                .rounded(px(Radius::SM))
                .cursor_pointer()
                .tooltip(ui_kit::Tooltip::text(&t, "Clic para ampliar el diagrama"))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.diagram_zoom = Some(1.0);
                    cx.notify();
                }))
                .child(
                    img(diagram.svg_path.clone())
                        .max_w(px(480.0))
                        .max_h(px(320.0))
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element()
        } else {
            div()
                .text_color(c.muted)
                .text_size(px(ty.ui_size_xs))
                .child("El diagrama no está disponible.")
                .into_any_element()
        };
        let table = diagram.table.clone();
        let dronte = present(cx);
        let open = Button::ghost("dronte-diagram-open", &t, "Abrir en Dronte")
            .size(ButtonSize::Sm)
            .disabled(!dronte)
            .tooltip(if dronte {
                "Abrir la tabla en Dronte (sin ejecutar)"
            } else {
                "Abre Dronte para usar esto"
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let sql = format!("SELECT * FROM {table}");
                let root = Some(this.cwd());
                this.hub.update(cx, |h, cx| {
                    h.emit_event(crate::hub::ChatEvent::OpenInDronte { sql, root }, cx);
                });
            }));
        let heading = diagram.heading();
        let close = IconButton::new("dronte-diagram-close", &t, Icon::Close)
            .size(22.0)
            .icon_size(10.0)
            .tooltip("Quitar el diagrama")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.dronte_diagram = None;
                this.diagram_zoom = None;
                cx.notify();
            }));
        Some(
            div()
                .id("dronte-diagram")
                .debug_selector(|| "dronte-diagram".to_string())
                .w_full()
                .min_w(px(0.0))
                .my(px(6.0))
                .p(px(12.0))
                .rounded(px(Radius::MD))
                .bg(c.surface_1)
                .border_1()
                .border_color(c.outline_soft)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(Icon::Grid, 14.0, c.accent))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .min_w_0()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.text)
                                .child(SharedString::from(heading)),
                        )
                        .when_some(diagram.subtitle, |d, subtitle| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_size(px(ty.ui_size_xs))
                                    .text_color(c.muted)
                                    .child(SharedString::from(subtitle)),
                            )
                        })
                        .child(close),
                )
                .child(image)
                .child(div().flex().flex_row().justify_end().child(open))
                .into_any_element(),
        )
    }

    /// Diagram zoom viewer: click on the card image opens it; `+`/`-` change the zoom.
    pub(crate) fn diagram_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let zoom = self.diagram_zoom?;
        let diagram = self.dronte_diagram.as_ref()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let w = (480.0 * zoom).clamp(120.0, 1600.0);
        let h = (320.0 * zoom).clamp(80.0, 1000.0);
        let scrim = Hsla {
            a: 0.82,
            ..Hsla::from(c.bg)
        };
        let zoom_out = IconButton::new("dronte-diagram-zoom-out", &t, Icon::ZoomOut)
            .size(28.0)
            .tooltip("Alejar")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if let Some(z) = this.diagram_zoom.as_mut() {
                    *z = (*z * 0.8).max(0.4);
                }
                cx.notify();
            }));
        let zoom_in = IconButton::new("dronte-diagram-zoom-in", &t, Icon::ZoomIn)
            .size(28.0)
            .tooltip("Acercar")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if let Some(z) = this.diagram_zoom.as_mut() {
                    *z = (*z * 1.25).min(4.0);
                }
                cx.notify();
            }));
        let close = IconButton::new("dronte-diagram-viewer-close", &t, Icon::Close)
            .size(28.0)
            .tooltip("Cerrar")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.diagram_zoom = None;
                cx.notify();
            }));
        Some(
            div()
                .id("dronte-diagram-viewer")
                .debug_selector(|| "dronte-diagram-viewer".to_string())
                .absolute()
                .inset_0()
                .occlude()
                .bg(scrim)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .p(px(16.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .max_w(px(420.0))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(ty.ui_size_md))
                                .text_color(c.text)
                                .child(SharedString::from(diagram.heading())),
                        )
                        .child(zoom_out)
                        .child(zoom_in)
                        .child(close),
                )
                .child(
                    div()
                        .p(px(10.0))
                        .rounded(px(Radius::MD))
                        .bg(c.surface_0)
                        .border_1()
                        .border_color(c.outline_soft)
                        .overflow_hidden()
                        .child(
                            img(diagram.svg_path.clone())
                                .w(px(w))
                                .h(px(h))
                                .object_fit(ObjectFit::Contain),
                        ),
                )
                .into_any_element(),
        )
    }
}
