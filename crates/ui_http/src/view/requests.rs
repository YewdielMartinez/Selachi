use std::time::Instant;

use gpui::{
    canvas, div, px, AnyElement, ClickEvent, ClipboardItem, Context, FontWeight,
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled,
};
use http_core::{AssertOutcome, CodeFormat, HttpResult};
use panel_api::Icon;
use theme::{Radius, Theme};
use ui_kit::{Button, ButtonSize, Disclosure, IconButton, MenuItem, ScrollArea, Spinner};

use super::*;

impl HttpPanel {
    pub(super) fn requests(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let Some(doc) = self.state.doc() else {
            return Self::empty_note(
                theme,
                "Abre un archivo .http o .rest del proyecto para lanzar sus peticiones.",
            );
        };
        if doc.requests().is_empty() {
            let text = doc.read_error.clone().unwrap_or_else(|| {
                "El archivo no tiene peticiones. Usa «GET url» y separa con «###».".to_string()
            });
            return Self::empty_note(theme, text);
        }
        let running = self.state.running_request();
        let rows = doc.requests().iter().enumerate().map(|(index, request)| {
            let selected = self.state.selected() == Some(index);
            let is_running = running == Some(index);
            let id = format!("http-req-{index}");
            let name = request.display_name();
            let method = request.method.clone();
            let url = request.url.clone();
            let method_color = method_color(theme, &method);
            let menu = self.menus.get(format!("http-req-{index}"));
            let mut row = div()
                .id(SharedString::from(id.clone()))
                .debug_selector(move || id)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .px(px(6.))
                .py(px(4.))
                .rounded(px(Radius::CHIP))
                .cursor_pointer();
            if selected {
                row = row.bg(theme.selected_fill());
            }
            row = row
                .hover(move |style| style.bg(c.surface_2))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.state.select(index);
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(METHOD_COL))
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(method_color)
                        .child(method),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.text)
                        .child(name),
                )
                .child(
                    IconButton::new(
                        SharedString::from(format!("http-play-{index}")),
                        theme,
                        Icon::Play,
                    )
                    .size(24.0)
                    .icon_size(12.0)
                    .disabled(self.state.is_running())
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.state.select(index);
                            this.run_index(index, cx);
                        },
                    )),
                );
            if is_running {
                row = row.child(Spinner::new(c.accent));
            }
            row = row.child(menu.more_button(format!("http-req-{index}"), theme));
            let (view, copy_url, copy_name) = (cx.entity(), url, request.display_name());
            let running_now = self.state.is_running();
            let items = vec![
                MenuItem::action("run", "Ejecutar")
                    .icon(Icon::Play)
                    .disabled(running_now)
                    .on_select(move |_, cx| {
                        view.update(cx, |this, cx| {
                            this.state.select(index);
                            this.run_index(index, cx);
                        });
                    }),
                MenuItem::separator(),
                MenuItem::action("copy-url", "Copiar URL")
                    .icon(Icon::Copy)
                    .on_select(move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                    }),
                MenuItem::action("copy-name", "Copiar nombre")
                    .icon(Icon::Copy)
                    .on_select(move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_name.clone()));
                    }),
            ];
            menu.wrap(format!("ctx-http-req-{index}"), theme, items, row)
        });
        ScrollArea::new("http-requests", theme)
            .flex_col()
            .gap(px(1.))
            .max_h(px(REQUESTS_MAX_H))
            .children(rows)
            .into_any_element()
    }

    /// "Copiar como…": a button that opens the fetch / Python / reqwest menu under it.
    fn copy_as_button(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let handle = self.copy_menu.handle().clone();
        let bounds = self.copy_bounds.clone();
        let track = self.copy_bounds.clone();
        let view = cx.entity();
        let items: Vec<MenuItem> = CodeFormat::ALL
            .into_iter()
            .map(|format| {
                let view = view.clone();
                let id = match format {
                    CodeFormat::Fetch => "copy-fetch",
                    CodeFormat::Python => "copy-python",
                    CodeFormat::Reqwest => "copy-reqwest",
                };
                MenuItem::action(id, format.label())
                    .icon(Icon::Copy)
                    .on_select(move |_, cx| {
                        view.update(cx, |this, cx| this.copy_as(format, cx));
                    })
            })
            .collect();
        let button = div()
            .relative()
            .flex_none()
            .child(
                Button::ghost("http-copy-as", theme, "Copiar como…")
                    .size(ButtonSize::Sm)
                    .on_click(move |_, window, _| {
                        if let Some(b) = bounds.get() {
                            handle.toggle_below(b, window);
                        }
                    }),
            )
            .child(
                canvas(move |b, _, _| track.set(Some(b)), |_, (), _, _| {})
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
            );
        self.copy_menu
            .context("ctx-http-copy-as", theme, items, button)
            .into_any_element()
    }

    /// One line per assertion: pass / fail, the assertion as written and what was received.
    fn assertion_results(results: &[AssertOutcome], theme: &Theme) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let passed = results.iter().filter(|r| r.passed).count();
        let all_ok = passed == results.len();
        let rows = results.iter().map(|result| {
            let color = if result.passed { c.success } else { c.error };
            let mut row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .min_w(px(0.))
                .child(
                    div()
                        .flex_none()
                        .w(px(34.))
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color)
                        .child(if result.passed { "OK" } else { "Falla" }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.text)
                        .child(result.source.clone()),
                );
            if !result.passed {
                row = row.child(
                    div()
                        .flex_none()
                        .max_w(px(180.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(result.detail.clone()),
                );
            }
            row
        });
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if all_ok { c.success } else { c.error })
                    .child(format!("Aserciones · {passed}/{} correctas", results.len())),
            )
            .children(rows)
            .into_any_element()
    }

    fn header_row(headers: &[(String, String)], theme: &Theme) -> AnyElement {
        let ty = theme.typography;
        let c = theme.colors;
        let rows = headers.iter().map(|(name, value)| {
            div()
                .flex()
                .flex_row()
                .gap(px(4.))
                .min_w(px(0.))
                .py(px(1.))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(format!("{name}:")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.text)
                        .child(value.clone()),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(1.))
            .children(rows)
            .into_any_element()
    }

    fn body_text(result: &HttpResult, theme: &Theme) -> AnyElement {
        let ty = theme.typography;
        let c = theme.colors;
        let text = result.body_text();
        let truncated = text.len() > DISPLAY_LIMIT;
        let shown = if truncated {
            let mut end = DISPLAY_LIMIT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            format!(
                "{}\n\n(vista truncada a {}; la respuesta completa tiene {})",
                &text[..end],
                format_bytes(DISPLAY_LIMIT as u64),
                format_bytes(result.size())
            )
        } else {
            text
        };
        ScrollArea::new("http-body-text", theme)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p(px(8.))
            .font_family(ty.mono_family)
            .text_size(px(ty.ui_size_xs))
            .text_color(c.text)
            .child(shown)
            .into_any_element()
    }

    pub(super) fn response(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        if let Some(index) = self.state.running_request() {
            let label = self
                .state
                .doc()
                .and_then(|doc| doc.requests().get(index).map(|r| r.display_name()))
                .unwrap_or_else(|| "la petición".to_string());
            return div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .p(px(8.))
                .child(Spinner::new(c.accent))
                .child(Self::empty_note(theme, format!("Ejecutando {label}…")))
                .into_any_element();
        }
        let Some(run) = self.state.run() else {
            return Self::empty_note(theme, "Elige una petición y pulsa ▶ para ver su respuesta.");
        };

        let status = run.status();
        let (status_text, status_color) = match status {
            Some(code) => (code.to_string(), status_color(theme, code)),
            None => ("error".to_string(), c.error),
        };
        let mut meta = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .min_w(px(0.))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(Radius::CHIP))
                    .bg(c.surface_2)
                    .text_size(px(ty.ui_size_xs))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(status_color)
                    .child(status_text),
            );
        if let Outcome::Ok(result) = &run.outcome {
            meta = meta
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(format!("{} ms", result.elapsed.as_millis())),
                )
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(format_bytes(result.size())),
                );
        }
        meta = meta
            .child(div().flex_1().min_w(px(0.)))
            .child(
                Button::ghost("http-curl", theme, "Copiar curl")
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_curl(cx))),
            )
            .child(self.copy_as_button(theme, cx));

        let mut card = div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .rounded(px(Radius::CONTROL))
            .bg(c.surface_1)
            .border_1()
            .border_color(c.outline_soft)
            .child(meta);
        if !run.asserts.is_empty() {
            card = card.child(Self::assertion_results(&run.asserts, theme));
        }

        match &run.outcome {
            Outcome::Err(message) => {
                card = card.child(
                    ScrollArea::new("http-error", theme)
                        .flex_1()
                        .min_h_0()
                        .p(px(6.))
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.error)
                        .child(message.clone()),
                );
            }
            Outcome::Ok(result) => {
                let headers_id = "http-headers";
                let this = cx.entity().downgrade();
                card = card.child(
                    Disclosure::new(
                        headers_id,
                        theme,
                        format!("Cabeceras · {}", result.headers.len()),
                        self.state.headers_open(),
                    )
                    .toggled_at(self.toggled_at)
                    .on_toggle(move |_open, _, cx| {
                        let _ = this.update(cx, |panel, cx| {
                            panel.state.toggle_headers();
                            panel.toggled_at = Some(Instant::now());
                            cx.notify();
                        });
                    })
                    .body(Self::header_row(&result.headers, theme)),
                );
                let json_shown = result.is_json() && result.body.len() <= DISPLAY_LIMIT;
                let body: AnyElement = if json_shown {
                    ScrollArea::new("http-json-scroll", theme)
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .child(self.json_body.clone())
                        .into_any_element()
                } else {
                    Self::body_text(result, theme)
                };
                card = card.child(body);
            }
        }
        card.into_any_element()
    }
}
