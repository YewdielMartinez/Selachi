//! Text selection: starting / growing it, the clipboard and the drag auto-scroll. Moved out of
//! `terminal_view.rs`.

use super::*;
use std::time::Duration;
use gpui::ClipboardItem;
use term_core::SelectionKind;

impl TerminalView {
    /// The selected text, if any.
    pub(crate) fn selection_text(&self) -> Option<String> {
        self.session.as_ref().and_then(Session::selection_text)
    }

    /// "Enviar al chat": the host puts the selection in the composer as a code block.
    pub(crate) fn send_selection_to_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selection_text() {
            let cwd = self.cwd.clone();
            cx.emit(TerminalEvent::SendToChat { text, cwd });
        }
    }

    /// "Enviar a nota": the host adds the selection to the notes.
    pub(crate) fn send_selection_to_note(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selection_text() {
            let cwd = self.cwd.clone();
            cx.emit(TerminalEvent::SendToNote { text, cwd });
        }
    }

    /// "Explicar con agente": the host opens an agent chat with the selection.
    pub(crate) fn explain_selection_with_agent(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selection_text() {
            let cwd = self.cwd.clone();
            cx.emit(TerminalEvent::ExplainWithAgent { text, cwd });
        }
    }

    /// Drops the selection (typing, a click elsewhere).
    pub(super) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.has_selection {
            self.has_selection = false;
            if let Some(session) = &self.session {
                session.selection_clear();
            }
            cx.notify();
        }
    }

    /// The cell under `position` as `(terminal row, column, right half of the cell)`; `None` over
    /// a fold summary or outside the grid.
    fn selection_cell(&self, position: gpui::Point<Pixels>) -> Option<(usize, usize, bool)> {
        let ui = &self.block_ui;
        let (cw, ch) = ui.cell.get();
        let origin = ui.origin.get();
        if cw <= 0.0 || ch <= 0.0 {
            return None;
        }
        let x = f32::from(position.x) - f32::from(origin.x);
        let y = f32::from(position.y) - f32::from(origin.y);
        if y < 0.0 {
            return None;
        }
        let vis = (y / ch) as usize;
        let row = ui.rows.borrow().get(vis)?.term_row?;
        let col = if x < 0.0 { 0 } else { (x / cw) as usize };
        let right = x >= 0.0 && (x / cw).fract() >= 0.5;
        Some((row, col, right))
    }

    /// Left button down on the grid: a new selection starts here. A double click selects the
    /// word under the pointer, a triple click the line (dragging then grows it by words / lines).
    pub(crate) fn begin_selection(
        &mut self,
        position: gpui::Point<Pixels>,
        click_count: usize,
        cx: &mut Context<Self>,
    ) {
        self.selecting = false;
        let Some((row, col, right)) = self.selection_cell(position) else {
            self.clear_selection(cx);
            return;
        };
        let kind = match click_count {
            0 | 1 => SelectionKind::Chars,
            2 => SelectionKind::Word,
            _ => SelectionKind::Line,
        };
        if let Some(session) = &self.session {
            session.selection_start_kind(row, col, right, kind);
            self.selecting = true;
            self.has_selection = true;
            cx.notify();
        }
    }

    /// The pointer moved with the button down: the selection grows to the cell under it. Past the
    /// top or bottom edge the view scrolls (see [`TerminalView::autoscroll_tick`]).
    pub(crate) fn extend_selection(
        &mut self,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.selecting {
            return;
        }
        if self.edge_lines(position) != 0 {
            self.start_autoscroll(window, cx);
        }
        if let Some((row, col, right)) = self.selection_cell_clamped(position)
            && let Some(session) = &self.session
        {
            session.selection_update(row, col, right);
            cx.notify();
        }
    }

    /// Like [`TerminalView::selection_cell`] for a drag: a pointer above the grid is on its first
    /// row, below it on its last (the text it reaches is selected while the view scrolls).
    fn selection_cell_clamped(
        &self,
        position: gpui::Point<Pixels>,
    ) -> Option<(usize, usize, bool)> {
        let ui = &self.block_ui;
        let (cw, ch) = ui.cell.get();
        let origin = ui.origin.get();
        if cw <= 0.0 || ch <= 0.0 {
            return None;
        }
        let x = f32::from(position.x) - f32::from(origin.x);
        let y = f32::from(position.y) - f32::from(origin.y);
        let rows = ui.rows.borrow();
        let last = rows.len().checked_sub(1)?;
        let below = y >= 0.0 && (y / ch) as usize > last;
        let vis = if y < 0.0 {
            0
        } else {
            ((y / ch) as usize).min(last)
        };
        // A fold summary has no terminal row: use the nearest real one toward the pointer.
        let row = if y < 0.0 {
            rows[vis..].iter().find_map(|v| v.term_row)?
        } else {
            rows[..=vis].iter().rev().find_map(|v| v.term_row)?
        };
        let (col, right) = if below {
            (usize::MAX / 2, true) // past the last row: through the end of its line
        } else if x < 0.0 {
            (0, false)
        } else {
            ((x / cw) as usize, (x / cw).fract() >= 0.5)
        };
        Some((row, col, right))
    }

    /// Lines to scroll per tick for a drag at `position`: positive above the grid (into history),
    /// negative below it, 0 inside. Faster the farther out the pointer is.
    fn edge_lines(&self, position: gpui::Point<Pixels>) -> i32 {
        let (_, ch) = self.block_ui.cell.get();
        if ch <= 0.0 {
            return 0;
        }
        let top = f32::from(self.block_ui.origin.get().y);
        let rows = self.block_ui.rows.borrow().len() as f32;
        let bottom = top + rows * ch;
        let y = f32::from(position.y);
        let speed = |d: f32| ((d / ch).ceil() as i32).clamp(1, 8);
        if y < top {
            speed(top - y)
        } else if y > bottom {
            -speed(y - bottom)
        } else {
            0
        }
    }

    /// Starts the drag auto-scroll timer (once). It ticks only while a drag is past an edge, so an
    /// idle terminal has no timer.
    fn start_autoscroll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.autoscroll_active {
            return;
        }
        self.autoscroll_active = true;
        self._autoscroll = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(45))
                    .await;
                let go = this.update_in(cx, |view, window, cx| {
                    let more = view.autoscroll_tick(window.mouse_position(), cx);
                    if !more {
                        view.autoscroll_active = false;
                    }
                    more
                });
                if !matches!(go, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// One auto-scroll step; `false` ends the timer (button released, pointer back inside).
    pub(crate) fn autoscroll_tick(
        &mut self,
        position: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.selecting {
            return false;
        }
        let lines = self.edge_lines(position);
        if lines == 0 {
            return false;
        }
        if let Some(session) = &self.session {
            session.scroll(lines);
            if let Some((row, col, right)) = self.selection_cell_clamped(position) {
                session.selection_update(row, col, right);
            }
            cx.notify();
        }
        true
    }

    /// Left button up: the selection is final; with `terminal.copy_on_select` it is copied now.
    pub(crate) fn end_selection(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.selecting) {
            return;
        }
        let text = self.selection_text();
        self.has_selection = text.is_some();
        if let Some(text) = text
            && TermSettings::current(cx).copy_on_select
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }
}
