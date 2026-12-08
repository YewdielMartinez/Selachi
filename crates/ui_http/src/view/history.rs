use std::time::Instant;

use gpui::{AnyElement, ClipboardItem, Context, IntoElement, ParentElement, Styled, div, px};
use panel_api::Icon;
use theme::Theme;
use ui_kit::{Disclosure, MenuItem, ReflowList};

use super::*;

impl HttpPanel {
    pub(super) fn history(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        if self.state.history().is_empty() {
            return div().into_any_element();
        }
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let rows = self.state.history().iter().map(|entry| {
            let (status_text, color) = match entry.status {
                Some(code) => (code.to_string(), status_color(theme, code)),
                None => ("error".to_string(), c.error),
            };
            // A stable key per entry (new entries come in on top; same-second repeats get a count).
            let base = format!("{}-{}-{}", entry.timestamp, entry.method, entry.url);
            let n = seen.entry(base.clone()).or_insert(0);
            let key = format!("hist-{base}-{n}");
            *n += 1;
            let (copy_url, copy_both) =
                (entry.url.clone(), format!("{} {}", entry.method, entry.url));
            let items = vec![
                MenuItem::action("copy-url", "Copiar URL")
                    .icon(Icon::Copy)
                    .on_select(move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                    }),
                MenuItem::action("copy-line", "Copiar método y URL")
                    .icon(Icon::Copy)
                    .on_select(move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_both.clone()));
                    }),
            ];
            let line = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .min_w(px(0.))
                .py(px(2.))
                .child(
                    div()
                        .w(px(34.))
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(color)
                        .child(status_text),
                )
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(entry.method.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.text)
                        .child(entry.url.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(format!("{} ms", entry.elapsed_ms)),
                );
            let el = self
                .menus
                .get(key.clone())
                .wrap(format!("ctx-{key}"), theme, items, line);
            (key, el)
        });
        let this = cx.entity().downgrade();
        Disclosure::new(
            "http-history",
            theme,
            format!("Historial · {}", self.state.history().len()),
            self.state.history_open(),
        )
        .toggled_at(self.toggled_at)
        .on_toggle(move |_open, _, cx| {
            let _ = this.update(cx, |panel, cx| {
                panel.state.toggle_history();
                panel.toggled_at = Some(Instant::now());
                cx.notify();
            });
        })
        .body(
            ReflowList::new("http-history-list")
                .w_full()
                .gap(px(1.))
                .items(rows),
        )
        .into_any_element()
    }
}
