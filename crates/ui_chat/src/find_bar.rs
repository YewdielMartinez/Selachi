//! "Buscar en el hilo" (`Ctrl+F`): a small bar over the conversation that finds text in the
//! thread's stored messages (user, assistant and tool output), scrolls the virtual list to the
//! current hit and tints the matches where rows paint their text.
//!
//! The matching is pure and lives on the stored text ([`FindState`]); the paint hook is
//! [`Highlight`], handed to `md` so the rendered spans carry the tint. Nothing here polls: the
//! matches are recomputed only when the query changes or the thread rows are rebuilt.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div,
    prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::{Icon, IconButton, TextField, TextFieldEvent, icon};

use crate::chat_view::ChatView;
use crate::rows::{ChatRow, RowKind};

/// Key context of the chat body: `Ctrl+F` is bound here, so it only fires while a chat view owns
/// the focus (the terminal and the other viewers have their own contexts).
pub const KEY_CONTEXT: &str = "ChatView";

/// One hit: the row it belongs to and the byte range inside that row's search text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindMatch {
    pub row: usize,
    pub range: Range<usize>,
}

/// The query, with its matches. `current` indexes `matches`.
#[derive(Clone, Debug, Default)]
pub struct FindState {
    pub open: bool,
    pub query: String,
    pub match_case: bool,
    pub matches: Vec<FindMatch>,
    pub current: usize,
    /// `Esc` was pressed: the next paint closes the bar (it needs the window to refocus).
    pub pending_close: bool,
}

impl FindState {
    pub fn reset(&mut self) {
        self.open = false;
        self.query.clear();
        self.matches.clear();
        self.current = 0;
        self.pending_close = false;
    }

    /// Recomputes the hits over `rows`, keeping the current one when it still exists.
    pub fn recompute(&mut self, rows: &[Rc<ChatRow>]) {
        let texts: Vec<Option<String>> = rows.iter().map(|r| search_text(r)).collect();
        self.recompute_texts(texts.iter().map(|t| t.as_deref()));
    }

    /// Recomputes from plain strings indexed by row (what the tests use).
    pub fn recompute_texts<'a>(&mut self, texts: impl IntoIterator<Item = Option<&'a str>>) {
        self.matches.clear();
        if self.query.is_empty() {
            self.current = 0;
            return;
        }
        for (row, text) in texts.into_iter().enumerate() {
            let Some(text) = text else { continue };
            for range in find_all(text, &self.query, self.match_case) {
                self.matches.push(FindMatch { row, range });
            }
        }
        self.current = self.current.min(self.matches.len().saturating_sub(1));
    }

    /// The query or the case flag changed: go back to the first hit.
    pub fn retarget(&mut self, rows: &[Rc<ChatRow>]) {
        self.current = 0;
        self.recompute(rows);
    }

    /// `(current, total)`, both 0 when there is nothing to show.
    pub fn position(&self) -> (usize, usize) {
        if self.matches.is_empty() {
            (0, 0)
        } else {
            (self.current + 1, self.matches.len())
        }
    }

    pub fn current_row(&self) -> Option<usize> {
        self.matches.get(self.current).map(|m| m.row)
    }

    /// Moves to the next hit, wrapping around.
    pub fn next(&mut self) {
        if !self.matches.is_empty() {
            self.current = (self.current + 1) % self.matches.len();
        }
    }

    /// Moves to the previous hit, wrapping around.
    pub fn prev(&mut self) {
        if !self.matches.is_empty() {
            self.current = (self.current + self.matches.len() - 1) % self.matches.len();
        }
    }

    /// The tint to apply while rows paint, `None` when there is nothing to mark.
    pub fn highlight(&self) -> Option<Highlight> {
        (self.open && !self.query.is_empty()).then(|| Highlight {
            query: self.query.clone(),
            match_case: self.match_case,
        })
    }
}

/// The paint hint: every occurrence of `query` in a rendered text gets the match tint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Highlight {
    pub query: String,
    pub match_case: bool,
}

impl Highlight {
    pub fn ranges(&self, text: &str) -> Vec<Range<usize>> {
        find_all(text, &self.query, self.match_case)
    }
}

/// Background of a match: the accent token, heavily faded (never a raw hex).
pub fn tint(theme: &Theme) -> gpui::Rgba {
    gpui::Rgba {
        a: 0.30,
        ..theme.colors.accent
    }
}

/// All the (non-overlapping) occurrences of `query` in `text`, as byte ranges.
pub fn find_all(text: &str, query: &str, match_case: bool) -> Vec<Range<usize>> {
    if query.is_empty() || text.is_empty() {
        return Vec::new();
    }
    if match_case {
        return text
            .match_indices(query)
            .map(|(i, m)| i..i + m.len())
            .collect();
    }
    // Case-insensitive: compare one folded char at a time so the ranges stay valid byte offsets of
    // the original text (their byte length is never assumed from the folded form).
    let folded: Vec<(usize, char)> = text
        .char_indices()
        .map(|(i, c)| (i, c.to_lowercase().next().unwrap_or(c)))
        .collect();
    let needle: Vec<char> = query
        .chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect();
    if needle.is_empty() || needle.len() > folded.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + needle.len() <= folded.len() {
        if (0..needle.len()).all(|k| folded[i + k].1 == needle[k]) {
            let start = folded[i].0;
            let end = folded
                .get(i + needle.len())
                .map_or(text.len(), |(b, _)| *b);
            out.push(start..end);
            i += needle.len();
        } else {
            i += 1;
        }
    }
    out
}

/// The text a row offers to the search (message body, tool output, labels).
fn search_text(row: &ChatRow) -> Option<String> {
    match &row.kind {
        RowKind::User { text, .. } => Some(text.clone()),
        RowKind::Text { body, .. } => Some(body.text().to_string()),
        RowKind::Thinking { text, .. } => Some(text.clone()),
        RowKind::Explored { label, items, .. } => {
            let mut s = label.clone();
            for it in items {
                s.push('\n');
                s.push_str(&it.label);
            }
            Some(s)
        }
        RowKind::Command { cmd, output, .. } => {
            let mut s = cmd.clone();
            if let Some(o) = output {
                s.push('\n');
                s.push_str(o);
            }
            Some(s)
        }
        RowKind::Edit {
            path,
            title,
            summary,
            ..
        } => {
            let mut s = title.clone();
            if let Some(p) = path {
                s.push('\n');
                s.push_str(p);
            }
            if let Some(sm) = summary {
                s.push('\n');
                s.push_str(sm);
            }
            Some(s)
        }
        RowKind::Tool {
            title, summary, ..
        } => {
            let mut s = title.clone();
            if let Some(sm) = summary {
                s.push('\n');
                s.push_str(sm);
            }
            Some(s)
        }
        RowKind::Skill { name } => Some(name.clone()),
        RowKind::Approval { tool, detail, .. } => Some(format!("{tool}\n{detail}")),
        RowKind::System { text } => Some(text.clone()),
        RowKind::Checkpoint { label, .. } => Some(label.clone()),
        RowKind::Error { text } => Some(text.clone()),
        RowKind::Footer { .. }
        | RowKind::Working
        | RowKind::Limit { .. }
        | RowKind::Images { .. }
        | RowKind::Plan { .. }
        | RowKind::Todos { .. }
        | RowKind::TurnSummary { .. } => None,
    }
}

impl ChatView {
    /// The tint the rows paint with, when the bar is open with a query.
    pub(crate) fn find_highlight(&self) -> Option<Highlight> {
        self.find.highlight()
    }

    /// `Ctrl+F` in a thread: opens (or focuses) the find bar.
    pub(crate) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.thread_id().is_none() {
            return;
        }
        if self.find.open {
            if let Some(field) = self.find_field.clone() {
                field.read(cx).focus(window);
            }
            return;
        }
        self.find.open = true;
        if self.find_field.is_none() {
            let theme = self.theme;
            let field =
                cx.new(|cx| TextField::new(theme, cx).placeholder("Buscar en el hilo"));
            let sub = cx.subscribe(&field, |this, field, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed => {
                    this.find.query = field.read(cx).text().to_string();
                    this.find.retarget(&this.rows);
                    this.find_scroll_current();
                    cx.notify();
                }
                TextFieldEvent::Submit => this.find_step(true, cx),
                TextFieldEvent::SubmitReverse => this.find_step(false, cx),
                TextFieldEvent::Cancel => {
                    this.find.pending_close = true;
                    cx.notify();
                }
                _ => {}
            });
            self.find_subs = vec![sub];
            self.find_field = Some(field);
        }
        if let Some(field) = self.find_field.clone() {
            field.read(cx).focus(window);
        }
        self.find.retarget(&self.rows);
        self.find_scroll_current();
        cx.notify();
    }

    /// Recomputes the hits against the current rows (called from `sync` when they change).
    pub(crate) fn find_refresh(&mut self) {
        if self.find.open {
            self.find.recompute(&self.rows);
        }
    }

    /// Closes the bar and clears its state (the field text is cleared on the next paint).
    pub(crate) fn close_find(&mut self, cx: &mut Context<Self>) {
        self.find.reset();
        if let Some(field) = self.find_field.clone() {
            field.update(cx, |field, cx| field.set_text("", cx));
        }
        cx.notify();
    }

    /// `Enter` / `Shift+Enter`: next / previous hit, wrapping.
    pub(crate) fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if forward {
            self.find.next();
        } else {
            self.find.prev();
        }
        self.find_scroll_current();
        cx.notify();
    }

    fn find_scroll_current(&self) {
        if let Some(row) = self.find.current_row() {
            self.list.scroll_to_reveal_item(row);
        }
    }

    /// The bar itself, at the top of the conversation.
    pub(crate) fn render_find_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (cur, total) = self.find.position();
        let no_hits = !self.find.query.is_empty() && total == 0;
        let label = if self.find.query.is_empty() {
            String::new()
        } else if no_hits {
            "Sin coincidencias".to_string()
        } else {
            format!("{cur} de {total}")
        };
        let field = self.find_field.clone();
        let case_on = self.find.match_case;
        let count_color = if no_hits { c.error } else { c.muted };
        let bar = div()
            .id("find-bar")
            .debug_selector(|| "find-bar".to_string())
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(Radius::SM))
            .bg(c.surface_1)
            .font_family(ty.ui_family)
            .child(icon(Icon::Search, 15.0, c.muted))
            .children(field.map(|f| div().flex_1().min_w_0().child(f)))
            .child(
                div()
                    .flex_none()
                    .min_w(px(92.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(count_color)
                    .child(SharedString::from(label)),
            )
            .child(
                div()
                    .id("find-case")
                    .flex_none()
                    .h(px(24.0))
                    .px(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(Radius::CHIP))
                    .cursor_pointer()
                    .when(case_on, |d| d.bg(c.surface_3))
                    .hover(move |s| s.bg(c.surface_2))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(if case_on { c.text } else { c.muted })
                    .tooltip(ui_kit::Tooltip::text(&t, "Distinguir mayúsculas y minúsculas"))
                    .child("Aa")
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                        this.find.match_case = !this.find.match_case;
                        this.find.retarget(&this.rows);
                        this.find_scroll_current();
                        cx.notify();
                    })),
            )
            .child(
                IconButton::new("find-prev", &t, Icon::ArrowUp)
                    .size(26.0)
                    .disabled(total == 0)
                    .tooltip("Anterior (Shift+Enter)")
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                        this.find_step(false, cx)
                    })),
            )
            .child(
                IconButton::new("find-next", &t, Icon::ArrowDown)
                    .size(26.0)
                    .disabled(total == 0)
                    .tooltip("Siguiente (Enter)")
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                        this.find_step(true, cx)
                    })),
            )
            .child(
                IconButton::new("find-close", &t, Icon::Close)
                    .size(26.0)
                    .tooltip("Cerrar (Esc)")
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                        this.close_find(cx)
                    })),
            );
        div()
            .w_full()
            .flex_none()
            .pb(px(6.0))
            .child(self.column(bar))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts<'a>(v: &'a [&'a str]) -> impl Iterator<Item = Option<&'a str>> {
        v.iter().copied().map(Some)
    }

    #[test]
    fn finds_every_occurrence_case_sensitively() {
        assert_eq!(find_all("hola HOLA hola", "hola", true), vec![0..4, 10..14]);
        assert_eq!(find_all("hola", "HOLA", true), Vec::<Range<usize>>::new());
    }

    #[test]
    fn finds_case_insensitively_by_default() {
        let hits = find_all("Hola hOLA", "hola", false);
        assert_eq!(hits.len(), 2);
        assert_eq!(&"Hola hOLA"[hits[0].clone()], "Hola");
    }

    #[test]
    fn unicode_ranges_point_at_char_boundaries() {
        let text = "café y CAFÉ, ñandú";
        let hits = find_all(text, "café", false);
        assert_eq!(hits.len(), 2);
        assert_eq!(&text[hits[0].clone()], "café");
        assert_eq!(&text[hits[1].clone()], "CAFÉ");
        let hits = find_all(text, "ñandú", false);
        assert_eq!(hits.len(), 1);
        assert_eq!(&text[hits[0].clone()], "ñandú");
    }

    #[test]
    fn multiple_hits_per_message_and_row_index() {
        let mut st = FindState {
            open: true,
            query: "error".into(),
            ..FindState::default()
        };
        st.recompute_texts(texts(&["error uno error", "sin nada", "otro ERROR"]));
        assert_eq!(st.matches.len(), 3);
        assert_eq!(st.matches[0].row, 0);
        assert_eq!(st.matches[1].row, 0);
        assert_eq!(st.matches[2].row, 2);
        assert_eq!(st.position(), (1, 3));
    }

    #[test]
    fn next_and_prev_wrap() {
        let mut st = FindState {
            open: true,
            query: "a".into(),
            ..FindState::default()
        };
        st.recompute_texts(texts(&["aa"]));
        assert_eq!(st.position(), (1, 2));
        st.next();
        assert_eq!(st.position(), (2, 2));
        st.next();
        assert_eq!(st.position(), (1, 2));
        st.prev();
        assert_eq!(st.position(), (2, 2));
        st.prev();
        assert_eq!(st.position(), (1, 2));
    }

    #[test]
    fn empty_query_has_no_hits() {
        let mut st = FindState::default();
        st.recompute_texts(texts(&["algo"]));
        assert!(st.matches.is_empty());
        assert_eq!(st.position(), (0, 0));
        assert!(st.highlight().is_none());
    }
}
