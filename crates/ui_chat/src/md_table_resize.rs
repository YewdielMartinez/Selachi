//! Resizable columns of the Markdown tables in the chat. Dragging the border between two header
//! cells moves width from one column to its neighbour (the table keeps its total width); a
//! double click on the border puts the columns back to equal widths. Widths are fractions of the
//! table width kept per `(row, table)` for the session; nothing runs at rest (the move/up
//! listeners exist only while a border is being dragged).

use std::cell::RefCell;
use std::collections::HashMap;

/// Narrowest a column can get, as a fraction of the table width.
pub(crate) const MIN_FRACTION: f32 = 0.05;

/// One table of one chat row (`row` is the row's id base, `table` its order in the document).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TableKey {
    pub row: usize,
    pub table: usize,
}

struct Drag {
    key: TableKey,
    col: usize,
    start_x: f32,
    start: Vec<f32>,
    width: f32,
}

thread_local! {
    static WIDTHS: RefCell<HashMap<TableKey, Vec<f32>>> = RefCell::new(HashMap::new());
    static DRAG: RefCell<Option<Drag>> = const { RefCell::new(None) };
}

fn equal(n: usize) -> Vec<f32> {
    vec![1.0 / n.max(1) as f32; n]
}

/// Column fractions of `key` for `n` columns (equal when never resized or the shape changed).
pub(crate) fn fractions(key: TableKey, n: usize) -> Option<Vec<f32>> {
    WIDTHS.with(|w| w.borrow().get(&key).filter(|f| f.len() == n).cloned())
}

/// `start` with the border after `col` moved by `delta` (a fraction of the table width): `col`
/// grows and `col + 1` shrinks by the same amount, neither below [`MIN_FRACTION`].
pub(crate) fn resized(start: &[f32], col: usize, delta: f32) -> Vec<f32> {
    let mut out = start.to_vec();
    if col + 1 >= out.len() {
        return out;
    }
    let low = MIN_FRACTION - out[col];
    let high = out[col + 1] - MIN_FRACTION;
    let delta = if low > high { 0.0 } else { delta.clamp(low, high) };
    out[col] += delta;
    out[col + 1] -= delta;
    out
}

/// Mouse down on the border after `col` at window x `x`; `width` is the table width in px.
pub(crate) fn start_drag(key: TableKey, col: usize, x: f32, width: f32, n: usize) {
    if width <= 0.0 || col + 1 >= n {
        return;
    }
    let start = fractions(key, n).unwrap_or_else(|| equal(n));
    DRAG.with(|d| {
        *d.borrow_mut() = Some(Drag {
            key,
            col,
            start_x: x,
            start,
            width,
        })
    });
}

/// Whether a border of `key` is being dragged (its table then listens to the mouse).
pub(crate) fn is_dragging(key: TableKey) -> bool {
    DRAG.with(|d| d.borrow().as_ref().is_some_and(|drag| drag.key == key))
}

/// Mouse moved to window x `x` during a drag. Returns whether the widths changed.
pub(crate) fn drag_to(x: f32) -> bool {
    let next = DRAG.with(|d| {
        let d = d.borrow();
        let drag = d.as_ref()?;
        let delta = (x - drag.start_x) / drag.width;
        Some((drag.key, resized(&drag.start, drag.col, delta)))
    });
    let Some((key, next)) = next else {
        return false;
    };
    WIDTHS.with(|w| {
        let mut w = w.borrow_mut();
        if w.get(&key) == Some(&next) {
            return false;
        }
        w.insert(key, next);
        true
    })
}

/// Mouse up: ends the drag. Returns whether one was running.
pub(crate) fn end_drag() -> bool {
    DRAG.with(|d| d.borrow_mut().take().is_some())
}

/// Double click on a border: equal widths again.
pub(crate) fn reset(key: TableKey) -> bool {
    WIDTHS.with(|w| w.borrow_mut().remove(&key).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &[f32], b: &[f32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    #[test]
    fn moving_a_border_trades_width_with_the_neighbour_and_keeps_the_total() {
        let start = equal(4);
        let out = resized(&start, 1, 0.10);
        assert!(close(&out, &[0.25, 0.35, 0.15, 0.25]), "{out:?}");
        assert!((out.iter().sum::<f32>() - 1.0).abs() < 1e-4);
        // Clamped so the neighbour keeps its minimum.
        let out = resized(&start, 1, 0.9);
        assert!((out[2] - MIN_FRACTION).abs() < 1e-4, "{out:?}");
        let out = resized(&start, 1, -0.9);
        assert!((out[1] - MIN_FRACTION).abs() < 1e-4, "{out:?}");
        // The last column has no border to its right.
        assert!(close(&resized(&start, 3, 0.1), &start));
    }

    #[test]
    fn a_drag_stores_widths_per_table_and_double_click_resets() {
        let key = TableKey { row: 9001, table: 0 };
        let other = TableKey { row: 9001, table: 1 };
        assert_eq!(fractions(key, 2), None);
        start_drag(key, 0, 100.0, 400.0, 2);
        assert!(is_dragging(key) && !is_dragging(other));
        assert!(drag_to(140.0));
        assert!(!drag_to(140.0), "same position, nothing changes");
        assert!(end_drag());
        assert!(!is_dragging(key));
        let f = fractions(key, 2).unwrap();
        assert!(close(&f, &[0.6, 0.4]), "{f:?}");
        assert_eq!(fractions(other, 2), None);
        // A different column count (the message changed) falls back to equal widths.
        assert_eq!(fractions(key, 3), None);
        assert!(reset(key));
        assert_eq!(fractions(key, 2), None);
        assert!(!drag_to(10.0), "no drag running");
    }
}
