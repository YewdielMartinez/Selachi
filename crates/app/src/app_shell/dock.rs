//! A chat thread docked beside or under the panes (ola 12A, problem 3): the same `ChatTab` entity
//! the main zone would show, hosted in a card of the center column instead of a tab. It is not a
//! tab (the sidebar and the strip do not list it); "Volver a pestañas" gives it back.
//!
//! The chat crate exposes no panel view of a single thread, so the dock embeds `ChatTab::content`
//! (its `ChatView`). A dedicated `ChatPanelProvider` in `ui_chat` would let the right *panel* zone
//! host it too; until then the dock lives in the center column, which costs nothing at rest.

use super::*;
use ui_kit::{Icon, IconButton};

/// Where the dock sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DockPlace {
    Right,
    Bottom,
}

/// Default width / height of the dock.
const RIGHT_W: f32 = 400.0;
const BOTTOM_H: f32 = 300.0;
/// Smallest the dock can be dragged to.
const MIN_W: f32 = 300.0;
const MIN_H: f32 = 180.0;
/// Height of the dock's header (the same as the panes' header rows, consistent zone headers).
const HEADER_H: f32 = 30.0;

pub(super) struct ChatDock {
    pub place: DockPlace,
    pub slot: TabSlot,
    /// Width (right) or height (bottom).
    pub size: f32,
}

/// The dock size after dragging its inner edge by `delta` (towards the panes = bigger), within
/// `[min, max]` of the area the panes and the dock share.
pub(super) fn dragged_dock_size(start: f32, delta: f32, total: f32, place: DockPlace) -> f32 {
    let min = match place {
        DockPlace::Right => MIN_W,
        DockPlace::Bottom => MIN_H,
    };
    let max = (total * 0.65).max(min);
    (start - delta).round().clamp(min, max)
}

impl AppShell {
    /// The thread shown in the dock, if any.
    pub(super) fn docked_thread(&self, cx: &App) -> Option<ThreadId> {
        self.dock
            .as_ref()
            .and_then(|d| d.slot.handle.downcast::<ChatTab>())
            .and_then(|t| t.read(cx).thread_id())
    }

    pub(super) fn is_docked(&self, id: TabId) -> bool {
        self.dock.as_ref().is_some_and(|d| d.slot.handle.id() == id)
    }

    /// Moves the chat tab `id` out of the main zone into the dock (the dock's previous chat, if
    /// any, goes back to the tabs first).
    pub(crate) fn dock_chat(
        &mut self,
        id: TabId,
        place: DockPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_docked(id) {
            self.move_dock(place, cx);
            return;
        }
        if !self
            .slot(id)
            .is_some_and(|s| s.handle.downcast::<ChatTab>().is_some())
        {
            self.show_hint(Hint::text("Solo un chat se puede acoplar como panel"), cx);
            return;
        }
        self.undock_chat(false, window, cx);
        let Some(ix) = self.tabs.iter().position(|t| t.handle.id() == id) else {
            return;
        };
        let slot = self.tabs.remove(ix);
        self.tabstate.forget(id);
        let remaining = self.tab_ids();
        self.splits.panes.remove(id, &remaining, ix);
        if self.splits.panes.focused_tab().is_none()
            && let Some(t) = remaining.get(ix).or_else(|| remaining.last()).copied()
        {
            self.splits.panes.show(t);
        }
        let size = match place {
            DockPlace::Right => RIGHT_W,
            DockPlace::Bottom => BOTTOM_H,
        };
        slot.handle.focus(window, cx);
        self.dock = Some(ChatDock { place, slot, size });
        self.recompute_layout(true, cx);
        self.mark_session_dirty(cx);
        self.refresh(cx);
    }

    /// The dock's chat goes back to the tabs (`show`: and comes to the front).
    pub(crate) fn undock_chat(&mut self, show: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dock) = self.dock.take() else { return };
        let id = dock.slot.handle.id();
        self.tabs.push(dock.slot);
        if show {
            self.show_new_tab(id, window, cx);
        }
        self.mark_session_dirty(cx);
        self.refresh(cx);
    }

    /// Right <-> bottom.
    pub(super) fn move_dock(&mut self, place: DockPlace, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dock
            && d.place != place
        {
            d.place = place;
            d.size = match place {
                DockPlace::Right => RIGHT_W,
                DockPlace::Bottom => BOTTOM_H,
            };
            self.refresh(cx);
        }
    }

    /// The close button: the chat closes like a tab would (it asks first when it is running).
    pub(super) fn close_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.dock.as_ref().map(|d| d.slot.handle.id()) else {
            return;
        };
        self.request_close(id, window, cx);
    }

    /// Dock the active chat tab (palette, shortcut): `None` when the active tab is not a chat.
    pub(super) fn dock_active_chat(
        &mut self,
        place: DockPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.active_id() {
            Some(id) => self.dock_chat(id, place, window, cx),
            None => self.show_hint(Hint::text("Abre un chat para acoplarlo como panel"), cx),
        }
    }

    /// The panes with the dock beside or under them.
    pub(super) fn with_dock(
        &self,
        panes: impl IntoElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(d) = &self.dock else {
            return panes.into_any_element();
        };
        let c = self.theme.colors;
        let shell = cx.entity();
        let place = d.place;
        let size = d.size;
        let card = self.dock_card(window, cx);
        let gutter = {
            let start = size;
            div()
                .flex_none()
                .when(place == DockPlace::Right, |g| {
                    g.w(px(GUTTER)).h_full().cursor_col_resize()
                })
                .when(place == DockPlace::Bottom, |g| {
                    g.h(px(GUTTER)).w_full().cursor_row_resize()
                })
                .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, _, cx| {
                    let drag = match place {
                        DockPlace::Right => Drag::DockRight {
                            start_x: f32::from(e.position.x),
                            start_w: start,
                        },
                        DockPlace::Bottom => Drag::DockBottom {
                            start_y: f32::from(e.position.y),
                            start_h: start,
                        },
                    };
                    shell.update(cx, |s, _| s.start_drag(drag));
                })
        };
        let panes = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(panes);
        match place {
            DockPlace::Right => div()
                .size_full()
                .flex()
                .flex_row()
                .child(panes)
                .child(gutter)
                .child(
                    div()
                        .w(px(size))
                        .h_full()
                        .flex_none()
                        .min_h_0()
                        .child(card),
                )
                .into_any_element(),
            DockPlace::Bottom => div()
                .size_full()
                .flex()
                .flex_col()
                .bg(c.bg)
                .child(panes)
                .child(gutter)
                .child(
                    div()
                        .h(px(size))
                        .w_full()
                        .flex_none()
                        .min_w_0()
                        .child(card),
                )
                .into_any_element(),
        }
    }

    /// The dock's card: a header (agent mark, title, project, the buttons) and the chat.
    fn dock_card(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let _ = window;
        let Some(d) = &self.dock else {
            return div().into_any_element();
        };
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let info = d.slot.handle.info(cx);
        let place = d.place;
        let (a, b, e, f) = (cx.entity(), cx.entity(), cx.entity(), cx.entity());
        let sub = info.subtitle.clone();
        let header = div()
            .h(px(HEADER_H))
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .text_size(px(ty.ui_size_md))
            .text_color(c.muted)
            .child(crate::agents::lead_icon(&info.icon, 16.0, c.muted))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(c.text)
                    .child(info.title.clone()),
            )
            .children(sub.map(|s| {
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.outline)
                    .child(s)
            }))
            .child(div().flex_1())
            .children(info.status.map(|s| ui_kit::StatusGlyph::new(&t, s)))
            .child(
                IconButton::new("dock-move", &t, Icon::Layout)
                    .size(24.0)
                    .icon_size(14.0)
                    .tooltip(match place {
                        DockPlace::Right => "Mover abajo",
                        DockPlace::Bottom => "Mover a la derecha",
                    })
                    .on_click(move |_, _, cx| {
                        a.update(cx, |s, cx| {
                            s.move_dock(
                                match place {
                                    DockPlace::Right => DockPlace::Bottom,
                                    DockPlace::Bottom => DockPlace::Right,
                                },
                                cx,
                            )
                        })
                    }),
            )
            .child(
                IconButton::new("dock-tab", &t, Icon::Expand)
                    .size(24.0)
                    .icon_size(14.0)
                    .tooltip("Volver a pestañas")
                    .on_click(move |_, window, cx| {
                        b.update(cx, |s, cx| s.undock_chat(true, window, cx))
                    }),
            )
            .child(
                IconButton::new("dock-close", &t, Icon::Close)
                    .size(24.0)
                    .icon_size(12.0)
                    .tooltip("Cerrar el chat")
                    .on_click(move |_, window, cx| e.update(cx, |s, cx| s.close_dock(window, cx))),
            );
        let _ = f;
        div()
            .id("chat-dock")
            .size_full()
            .flex()
            .flex_col()
            .rounded(px(Radius::MD))
            .bg(c.surface_0)
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(d.slot.handle.content(cx)),
            )
            .into_any_element()
    }
}
