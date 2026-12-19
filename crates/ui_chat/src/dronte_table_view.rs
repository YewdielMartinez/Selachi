//! Painting half of the Dronte mini table (M4): fixed header, sortable columns, up to 50 rows in
//! a vertical scroll and TSV / «Abrir completo en Dronte» actions. No parsing or sorting here.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AnyElement, ClickEvent, Context, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::*, px,
};
use theme::Radius;
use ui_kit::{Button, ButtonSize, Icon, ScrollArea, Tooltip, icon};

use crate::chat_view::ChatView;
use crate::dronte_table::{DronteTable, MAX_VISIBLE_ROWS};
use crate::rows::RowKey;

impl ChatView {
    fn table_state_key(&self, row: &RowKey, table: &DronteTable) -> (RowKey, PathBuf) {
        (
            row.clone(),
            table
                .path
                .clone()
                .unwrap_or_else(|| PathBuf::from(table.tag())),
        )
    }

    /// Header clicked in a mini table: resorts once and repaints.
    pub(crate) fn toggle_table_sort(
        &mut self,
        row: RowKey,
        table: Rc<DronteTable>,
        column: usize,
        cx: &mut Context<Self>,
    ) {
        let key = self.table_state_key(&row, &table);
        let state = self.table_states.entry(key).or_default();
        state.toggle(&table, column);
        #[cfg(test)]
        crate::dronte_table::SORT_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        cx.notify();
    }

    /// Mini table painted inside a user message for a Dronte attachment.
    pub(crate) fn render_mini_table(
        &mut self,
        row: &RowKey,
        table: &Rc<DronteTable>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let tag = table.tag();
        let state_key = self.table_state_key(row, table);
        let order: Option<Vec<usize>> = self
            .table_states
            .get(&state_key)
            .map(|s| s.order.clone())
            .filter(|o| !o.is_empty());
        let sort = self.table_states.get(&state_key).and_then(|s| s.sort);
        let row_count = table.rows.len();
        let visible: Vec<usize> = match &order {
            Some(order) => order
                .iter()
                .copied()
                .filter(|&r| r < row_count)
                .take(MAX_VISIBLE_ROWS)
                .collect(),
            None => (0..row_count.min(MAX_VISIBLE_ROWS)).collect(),
        };
        let query = table.query.clone();
        let root = self.cwd();
        let present = crate::dronte::present(cx);
        let path_for_copy = table.clone();

        let mut header = div().flex().flex_row().flex_none();
        for (col, name) in table.columns.iter().enumerate() {
            let label = match sort {
                Some((sc, asc)) if sc == col => {
                    if asc {
                        format!("{name} ▲")
                    } else {
                        format!("{name} ▼")
                    }
                }
                _ => name.clone(),
            };
            let row_key = row.clone();
            let table_for_sort = table.clone();
            let head_id = format!("dronte-mini-head-{tag}-{col}");
            header = header.child(
                div()
                    .id(SharedString::from(head_id.clone()))
                    .debug_selector(move || head_id)
                    .flex_none()
                    .w(px(140.0))
                    .h(px(26.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(c.surface_3))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .tooltip(Tooltip::text(&t, "Ordenar por esta columna"))
                    .child(SharedString::from(label))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_table_sort(row_key.clone(), table_for_sort.clone(), col, cx)
                    })),
            );
        }

        let mut body = div().flex().flex_col();
        for &r in &visible {
            let mut cells = div().flex().flex_row().flex_none();
            for col in 0..table.columns.len() {
                let is_null = table.is_null(r, col);
                let text = if is_null {
                    "NULL".to_string()
                } else {
                    table.cell_text(r, col).to_string()
                };
                let mut cell = div()
                    .flex_none()
                    .w(px(140.0))
                    .h(px(24.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.text)
                    .child(SharedString::from(text));
                if is_null {
                    let null_id = format!("dronte-mini-null-{tag}-{r}-{col}");
                    cell = cell
                        .debug_selector(move || null_id)
                        .text_color(c.outline)
                        .italic();
                }
                cells = cells.child(cell);
            }
            body = body.child(cells);
        }

        let copy_id = format!("dronte-mini-copy-{tag}");
        let copy_wrap_id = copy_id.clone();
        let copy = div()
            .id(SharedString::from(copy_id))
            .debug_selector(move || copy_wrap_id)
            .child(
                Button::tonal(format!("dronte-copy-btn-{tag}"), &t, "Copiar")
                    .size(ButtonSize::Sm)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(path_for_copy.tsv()));
                    }),
            );
        let open_id = format!("dronte-mini-open-{tag}");
        let open_wrap_id = open_id.clone();
        let open_btn = div()
            .id(SharedString::from(open_id))
            .debug_selector(move || open_wrap_id)
            .child(
                Button::tonal(
                    format!("dronte-open-btn-{tag}"),
                    &t,
                    "Abrir completo en Dronte",
                )
                .size(ButtonSize::Sm)
                .disabled(!present)
                .tooltip(if present {
                    "Abrir esta consulta en Dronte (sin ejecutarla)"
                } else {
                    "Abre Dronte para usar esto"
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if !crate::dronte::present(cx) {
                        return;
                    }
                    let ev = crate::hub::ChatEvent::OpenInDronte {
                        sql: query.clone(),
                        root: Some(root.clone()),
                    };
                    this.hub.update(cx, |h, cx| h.emit_event(ev, cx));
                })),
            );

        let count_label = if row_count > MAX_VISIBLE_ROWS {
            format!("Dronte · {MAX_VISIBLE_ROWS} de {row_count} filas")
        } else {
            crate::dronte::rows_chip_label(row_count)
        };
        let toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(6.0))
            .child(icon(Icon::Grid, 14.0, c.muted))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(SharedString::from(count_label)),
            )
            .child(copy)
            .child(open_btn);
        let table_id = format!("dronte-mini-table-{tag}");
        div()
            .id(SharedString::from(table_id.clone()))
            .debug_selector(move || table_id)
            .w_full()
            .min_w(px(0.0))
            .mt(px(4.0))
            .rounded(px(Radius::SM))
            .bg(c.surface_1)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(
                div()
                    .id(SharedString::from(format!("dronte-mini-xscroll-{tag}")))
                    .w_full()
                    .min_w(px(0.0))
                    .overflow_x_scroll()
                    .flex()
                    .flex_col()
                    .child(div().bg(c.surface_2).flex().flex_row().child(header))
                    .child(
                        ScrollArea::new(SharedString::from(format!("dronte-mini-body-{tag}")), &t)
                            .max_h(px(260.0))
                            .w_full()
                            .child(body),
                    ),
            )
            .into_any_element()
    }
}
