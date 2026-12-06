//! Row menus: the right-click menu of a row (project, thread, file, process...) and its "..."
//! button open the very same [`ContextMenu`]. One [`RowMenu`] per row keeps the handle that lets the
//! button open the menu and the bounds the button reports; a [`RowMenus`] map keeps them by key so a
//! view can ask for the row's menu while it renders.
//!
//! ```ignore
//! let menu = self.menus.get(format!("proc-{pid}"));
//! let more = menu.more_button(format!("proc-{pid}"), &theme);          // the "..." button
//! menu.wrap(format!("proc-{pid}"), &theme, items, row_with(more))      // right click + button
//! ```

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, IntoElement, ParentElement, Pixels, SharedString, Styled, canvas, div,
};
use mk_icons::Icon;
use mk_ui::{ContextMenu, ContextMenuHandle, IconButton, MenuItem};
use theme::Theme;

/// Past this many remembered rows the map starts over (rows of a long-gone process or thread).
const MAX_ROW_MENUS: usize = 2048;

/// The state one row needs to open its menu from a "..." button.
#[derive(Clone, Default)]
pub struct RowMenu {
    handle: ContextMenuHandle,
    button: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl RowMenu {
    /// A menu that is not attached to a row yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The handle of the menu (open / close / `is_open`).
    pub fn handle(&self) -> &ContextMenuHandle {
        &self.handle
    }

    /// The "..." button: a click opens (or closes) the row's menu under the button. The wheel and
    /// the hover of the row pass through it.
    pub fn more_button(&self, id: impl Into<SharedString>, theme: &Theme) -> AnyElement {
        let id: SharedString = id.into();
        let handle = self.handle.clone();
        let track = self.button.clone();
        let bounds = self.button.clone();
        div()
            .relative()
            .flex_none()
            .child(
                IconButton::new(SharedString::from(format!("{id}-more")), theme, Icon::Dots)
                    .size(24.0)
                    .passthrough(true)
                    .tooltip("Más acciones")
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
            )
            .into_any_element()
    }

    /// `target` with the menu on right click (and on `Shift+F10`), sharing the handle with
    /// [`more_button`](Self::more_button).
    pub fn context(
        &self,
        id: impl Into<SharedString>,
        theme: &Theme,
        items: impl IntoIterator<Item = MenuItem>,
        target: impl IntoElement,
    ) -> ContextMenu {
        ContextMenu::new(id, theme)
            .handle(&self.handle)
            .items(items)
            .target(target)
    }

    /// [`context`](Self::context) laid out as a full-width row of a list.
    pub fn wrap(
        &self,
        id: impl Into<SharedString>,
        theme: &Theme,
        items: impl IntoIterator<Item = MenuItem>,
        target: impl IntoElement,
    ) -> AnyElement {
        div()
            .w_full()
            .min_w_0()
            .flex_none()
            .child(self.context(id, theme, items, target).fill(true))
            .into_any_element()
    }
}

/// The [`RowMenu`] of every row of a list, by key.
#[derive(Default)]
pub struct RowMenus {
    map: RefCell<HashMap<SharedString, RowMenu>>,
}

impl RowMenus {
    pub fn new() -> Self {
        Self::default()
    }

    /// The menu state of the row `key` (created on first use).
    pub fn get(&self, key: impl Into<SharedString>) -> RowMenu {
        let mut map = self.map.borrow_mut();
        if map.len() > MAX_ROW_MENUS {
            map.clear();
        }
        map.entry(key.into()).or_default().clone()
    }

    /// How many rows are remembered.
    pub fn len(&self) -> usize {
        self.map.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.borrow().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_key_gives_the_same_handle_and_the_map_is_bounded() {
        let menus = RowMenus::new();
        let a = menus.get("a");
        let b = menus.get("a");
        assert!(Rc::ptr_eq(&a.button, &b.button));
        assert_eq!(menus.len(), 1);
        for i in 0..(MAX_ROW_MENUS + 10) {
            menus.get(format!("k{i}"));
        }
        assert!(menus.len() <= MAX_ROW_MENUS + 1);
    }
}
