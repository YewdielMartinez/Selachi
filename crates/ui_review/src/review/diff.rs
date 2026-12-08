//! The unified diff: hunk and line rows, note cards placement and the scroll pane.
//!
//! Moved out of `review.rs`.

use gpui::{
    AnyElement, Context, FontWeight, HighlightStyle, Hsla, MouseButton, MouseDownEvent,
    SharedString, StyledText, div, prelude::*, px,
};
use ui_kit::{Button, Icon, ScrollArea, SectionLabel, icon};
use viewer_svc::{DiffLine, LineKind};

use crate::diff::{DiffRow, FileBody, FileDiff, anchor_of};
use crate::note::Note;
use crate::tone::{Tone, ink, tint};

use super::{MAX_LINE_BYTES, ROW_H, ROW_PAGE, ReviewView, digits_of, gutter_width};

impl ReviewView {
    fn line_row(
        &self,
        line: &DiffLine,
        digits: usize,
        in_range: bool,
        noted: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let bg: Option<Hsla> = if in_range {
            Some(tint(&theme, Tone::Info, 0.16))
        } else {
            match line.kind {
                LineKind::Added => Some(tint(&theme, Tone::Success, 0.13)),
                LineKind::Removed => Some(tint(&theme, Tone::Error, 0.13)),
                LineKind::Context => None,
            }
        };
        let (sign, sign_color): (&str, Hsla) = match line.kind {
            LineKind::Added => ("+", ink(&theme, Tone::Success)),
            LineKind::Removed => ("-", ink(&theme, Tone::Error)),
            LineKind::Context => (" ", c.outline.into()),
        };
        let strong = match line.kind {
            LineKind::Added => tint(&theme, Tone::Success, 0.34),
            _ => tint(&theme, Tone::Error, 0.34),
        };
        let mut text = line.text.clone();
        let mut marks: Vec<_> = line
            .inline
            .iter()
            .map(|r| {
                (
                    r.clone(),
                    HighlightStyle {
                        background_color: Some(strong),
                        ..HighlightStyle::default()
                    },
                )
            })
            .collect();
        if text.contains('\t') {
            text = text.replace('\t', "    ");
            marks.clear();
        }
        if text.len() > MAX_LINE_BYTES {
            let mut cut = MAX_LINE_BYTES;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            text.push('\u{2026}');
            marks.clear();
        }
        let anchor = anchor_of(line);
        let gutter_bg: Option<Hsla> = if noted {
            Some(tint(&theme, Tone::Warning, 0.28))
        } else {
            None
        };
        let hover = c.surface_4;
        let mut gutter = div()
            .id(SharedString::from(format!(
                "review-gutter-{}-{}",
                line.old_line.map_or_else(String::new, |n| n.to_string()),
                line.new_line.map_or_else(String::new, |n| n.to_string()),
            )))
            .flex_none()
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .text_color(if noted {
                ink(&theme, Tone::Warning)
            } else {
                c.outline.into()
            })
            .when_some(gutter_bg, |d, b| d.bg(b))
            // The 10 px note marker (a fixed slot, so numbers do not shift when a note appears).
            .child(div().flex_none().w(px(16.0)).pl(px(4.0)).when(noted, |d| {
                d.child(icon(Icon::Note, 10.0, ink(&theme, Tone::Warning)))
            }))
            .child(self.number_cell(line.old_line, digits))
            .child(self.number_cell(line.new_line, digits));
        if let Some((side, n)) = anchor {
            gutter = gutter
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .tooltip(ui_kit::Tooltip::text(
                    &theme,
                    "Clic: nota en esta línea · Mayús+clic: rango",
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                        this.begin_note(side, n, e.modifiers.shift, window, cx)
                    }),
                );
        }
        div()
            .w_full()
            .h(px(ROW_H))
            .flex()
            .flex_row()
            .items_center()
            .font_family(theme.typography.mono_family)
            .text_size(px(theme.typography.mono_size))
            .line_height(px(ROW_H))
            .text_color(c.text)
            .when_some(bg, |d, b| d.bg(b))
            .child(gutter)
            .child(
                div()
                    .flex_none()
                    .w(px(14.0))
                    .text_color(sign_color)
                    .child(sign),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(StyledText::new(SharedString::from(text)).with_highlights(marks)),
            )
            .into_any_element()
    }

    fn hunk_row(&self, header: &str) -> AnyElement {
        let ty = self.theme.typography;
        let c = self.theme.colors;
        div()
            .w_full()
            .h(px(ROW_H + 3.0))
            .px(px(16.0))
            .flex()
            .items_center()
            .bg(c.surface_1)
            .font_family(self.theme.typography.mono_family)
            .text_size(px(ty.ui_size_sm))
            .text_color(c.outline)
            .child(SharedString::from(header.to_owned()))
            .into_any_element()
    }

    fn indented(&self, digits: usize, child: AnyElement) -> AnyElement {
        div()
            .w_full()
            .pl(px(gutter_width(digits) * 2.0 + 14.0))
            .pr(px(16.0))
            .py(px(6.0))
            .child(child)
            .into_any_element()
    }

    pub(super) fn diff_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let Some(file) = self.files.get(self.selected) else {
            return self.message(Icon::Files, "Selecciona un archivo");
        };
        match file.body {
            FileBody::Binary => {
                return self.message(Icon::Files, "Archivo binario: no hay diff de texto");
            }
            FileBody::TooLarge => {
                return self.message(Icon::Files, "Archivo demasiado grande para mostrar su diff");
            }
            FileBody::Text => {}
        }

        let rows = self.diff_rows(file, cx);

        // One scroll for the whole file: its header and its rows (ScrollArea owns the wheel and the bar).
        let header = div()
            .w_full()
            .px(px(16.0))
            .py(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .text_size(px(theme.typography.ui_size_md))
            .text_color(c.muted)
            .child(ui_kit::file_icon(
                ui_kit::FileIcon::for_path(std::path::Path::new(&file.path)),
                16.0,
                c.muted,
            ))
            .child(
                div()
                    .text_color(c.text)
                    .font_weight(FontWeight::MEDIUM)
                    .child(SharedString::from(file.path.clone())),
            )
            .child(SharedString::from(format!(
                "+{} \u{2212}{}",
                file.added, file.removed
            )));
        ScrollArea::new("review-diff", &theme)
            .track_scroll(self.scroll.clone())
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .w_full()
                    .py(px(4.0))
                    .bg(c.surface_0)
                    .child(header)
                    .child(rows),
            )
            .into_any_element()
    }

    fn diff_rows(&self, file: &FileDiff, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let digits = digits_of(file);
        let file_notes = self.notes.for_path(&file.path);

        // Notes by the row they sit under; the rest are shown above the diff.
        let mut under: std::collections::HashMap<usize, Vec<&Note>> =
            std::collections::HashMap::new();
        let mut loose: Vec<&Note> = Vec::new();
        let mut noted_rows: std::collections::HashSet<usize> = std::collections::HashSet::new();
        for n in &file_notes {
            let end_row = if n.stale {
                None
            } else {
                file.row_of(n.side, n.end)
            };
            match end_row {
                Some(r) if r < self.shown_rows.min(file.rows.len()) => {
                    under.entry(r).or_default().push(n)
                }
                _ => loose.push(n),
            }
            if !n.stale {
                for l in n.start..=n.end {
                    if let Some(r) = file.row_of(n.side, l) {
                        noted_rows.insert(r);
                    }
                }
            }
        }
        let editor_under = self
            .editor
            .as_ref()
            .filter(|e| e.path == file.path)
            .and_then(|e| file.row_of(e.side, e.end));

        let mut rows = div().w_full().flex().flex_col().pb(px(24.0));
        if !loose.is_empty() {
            let mut block = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .px(px(16.0))
                .pt(px(12.0))
                .pb(px(8.0));
            block = block.child(SectionLabel::new(&theme, "Notas sin línea en el diff"));
            for n in &loose {
                block = block.child(self.note_card(n, cx));
            }
            rows = rows.child(block);
        }
        let shown = self.shown_rows.min(file.rows.len());
        for (ix, row) in file.rows.iter().enumerate().take(shown) {
            match row {
                DiffRow::Hunk(h) => rows = rows.child(self.hunk_row(h)),
                DiffRow::Line(l) => {
                    let in_range = self.editor.as_ref().is_some_and(|e| {
                        e.path == file.path
                            && anchor_of(l).is_some_and(|(side, n)| {
                                side == e.side && (e.start..=e.end).contains(&n)
                            })
                    });
                    rows = rows.child(self.line_row(
                        l,
                        digits,
                        in_range,
                        noted_rows.contains(&ix),
                        cx,
                    ));
                }
            }
            if let Some(notes) = under.get(&ix) {
                for n in notes {
                    rows = rows.child(self.indented(digits, self.note_card(n, cx)));
                }
            }
            if editor_under == Some(ix)
                && let Some(ed) = &self.editor
            {
                rows = rows.child(self.indented(digits, self.editor_card(ed, cx)));
            }
        }
        if shown < file.rows.len() {
            let more = (file.rows.len() - shown).min(ROW_PAGE);
            rows = rows.child(
                div().w_full().p(px(16.0)).flex().justify_center().child(
                    Button::tonal(
                        "review-more",
                        &theme,
                        format!(
                            "Mostrar {more} filas más ({} sin mostrar)",
                            file.rows.len() - shown
                        ),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.shown_rows += ROW_PAGE;
                        cx.notify();
                    })),
                ),
            );
        }
        rows.into_any_element()
    }
}
