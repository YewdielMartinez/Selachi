//! "Vista en columnas": 2–4 chat threads side by side, each a full [`ChatView`] (conversation and
//! composer) with its own worktree/cwd and live status. A tab enters this mode when the user picks
//! "Abrir al lado" on a thread (or from the compare flow); [`ColumnsView`] is hosted by
//! [`crate::ChatTab`] instead of its single [`ChatView`].
//!
//! The splitter is the shared [`Resizable`](ui_kit::Resizable); the ratios live in memory only.
//! Which threads are in columns is remembered per project by [`ChatHub`](crate::ChatHub) (also in
//! memory). Nothing runs while the user does nothing: the only background work is opening each
//! thread's runtime, once.

use std::path::PathBuf;

use chat_core::{ChatStore, ThreadId, ThreadRecord, ThreadStatus};
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, Focusable as _, IntoElement,
    MouseButton, MouseDownEvent, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, WeakEntity, Window, div, prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::{
    GhostButton, Icon, IconButton, Pill, Placement, Popover, Resizable, ResizablePane, RowStatus,
    ScrollArea, SplitDirection, StatusGlyph, agent_icon, icon, normalize_ratios,
};

use crate::chat_view::ChatView;
use crate::hub::ChatHub;
use crate::options::agent_mark;
use crate::tab::ChatTab;
use crate::widgets::menu_row;

/// Most threads one columns page shows at once.
pub const MAX_COLUMNS: usize = 4;

/// The threads a columns page shows, in order. Pure (the hub keeps one per project in memory).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColumnSet {
    pub threads: Vec<ThreadId>,
}

impl ColumnSet {
    /// A set with `threads` (duplicates dropped, capped at [`MAX_COLUMNS`]).
    pub fn new(threads: impl IntoIterator<Item = ThreadId>) -> Self {
        let mut set = Self::default();
        for id in threads {
            set.push(id);
        }
        set
    }

    pub fn len(&self) -> usize {
        self.threads.len()
    }

    pub fn is_empty(&self) -> bool {
        self.threads.is_empty()
    }

    pub fn contains(&self, id: ThreadId) -> bool {
        self.threads.contains(&id)
    }

    pub fn is_full(&self) -> bool {
        self.threads.len() >= MAX_COLUMNS
    }

    /// Adds `id` unless it is already there or the page is full. `false` when nothing changed.
    pub fn push(&mut self, id: ThreadId) -> bool {
        if self.contains(id) || self.is_full() {
            return false;
        }
        self.threads.push(id);
        true
    }

    /// Removes `id`. `false` when it was not there.
    pub fn remove(&mut self, id: ThreadId) -> bool {
        let before = self.threads.len();
        self.threads.retain(|x| *x != id);
        self.threads.len() != before
    }

    pub fn as_slice(&self) -> &[ThreadId] {
        &self.threads
    }
}

/// Opens `id` in the background (the same loading path a chat tab uses): a [`ChatView`] that shows
/// "Abriendo el hilo…" until the runtime is ready, then binds it. Never blocks the UI.
pub(crate) fn open_view<T: 'static>(
    hub: &Entity<ChatHub>,
    theme: Theme,
    store: ChatStore,
    id: ThreadId,
    cx: &mut Context<T>,
) -> Entity<ChatView> {
    let view = cx.new(|cx| ChatView::loading(hub.clone(), theme, cx));
    let task = cx.background_spawn(async move { store.open(id) });
    let weak = view.downgrade();
    cx.spawn(async move |_, cx| {
        let res = task.await;
        let _ = weak.update(cx, |v, cx| match res {
            Ok(rt) => v.bind_runtime(rt, cx),
            Err(e) => v.fail(format!("No se pudo abrir el hilo: {e}"), cx),
        });
    })
    .detach();
    view
}

/// The `RowStatus` of a thread, for the shared status glyph.
fn row_status(status: ThreadStatus) -> Option<RowStatus> {
    match status {
        ThreadStatus::Working => Some(RowStatus::Working),
        ThreadStatus::WaitingForInput => Some(RowStatus::Waiting),
        ThreadStatus::Done => Some(RowStatus::Done),
        ThreadStatus::Error => Some(RowStatus::Error),
        ThreadStatus::Idle => None,
    }
}

struct Column {
    thread: ThreadId,
    view: Entity<ChatView>,
    /// The view was created here: release it when the column goes away.
    owned: bool,
}

/// See the module docs.
pub struct ColumnsView {
    hub: Entity<ChatHub>,
    theme: Theme,
    store: ChatStore,
    /// Project the page belongs to (for the hub's in-memory "per project" set).
    project: Option<PathBuf>,
    columns: Vec<Column>,
    ratios: Vec<f32>,
    /// The owning tab, for "Volver al chat" and to publish the new set to the hub.
    tab: WeakEntity<ChatTab>,
    /// The header/controls are drawn (a tab's own columns page). The compare view embeds the
    /// splitter without them.
    chrome: bool,
    /// Each column has a close button (a columns page; the compare summary owns its runs).
    closable: bool,
    /// The "Añadir columna" picker is open.
    picker: bool,
    _hub_sub: Subscription,
}

impl ColumnsView {
    /// Builds the page for `ids`. `reuse` lets the owning tab donate its already-bound view for
    /// one of them instead of opening the same thread twice.
    pub(crate) fn new(
        hub: Entity<ChatHub>,
        theme: Theme,
        store: ChatStore,
        project: Option<PathBuf>,
        ids: &[ThreadId],
        reuse: Option<(ThreadId, Entity<ChatView>)>,
        tab: WeakEntity<ChatTab>,
        chrome: bool,
        closable: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut columns = Vec::with_capacity(ids.len().min(MAX_COLUMNS));
        for &id in ids.iter().take(MAX_COLUMNS) {
            if columns.iter().any(|c: &Column| c.thread == id) {
                continue;
            }
            let reused = reuse
                .as_ref()
                .filter(|(rid, _)| *rid == id)
                .map(|(_, v)| v.clone());
            let (view, owned) = match reused {
                Some(v) => (v, false),
                None => (open_view(&hub, theme, store.clone(), id, cx), true),
            };
            columns.push(Column {
                thread: id,
                view,
                owned,
            });
        }
        let ratios = ratios_for(columns.len());
        let sub = cx.observe(&hub, |_, _, cx| cx.notify());
        Self {
            hub,
            theme,
            store,
            project,
            columns,
            ratios,
            tab,
            chrome,
            closable,
            picker: false,
            _hub_sub: sub,
        }
    }

    /// The threads shown, left to right.
    pub fn threads(&self) -> Vec<ThreadId> {
        self.columns.iter().map(|c| c.thread).collect()
    }

    pub fn len(&self) -> usize {
        self.columns.len()
    }

    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// Adds `id` at the end. With `sync`, the hub remembers the new set (a user action, never from
    /// inside a hub update). `false` when it was already there or the page is full.
    pub(crate) fn add(
        &mut self,
        id: ThreadId,
        store: ChatStore,
        theme: Theme,
        sync: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.columns.iter().any(|c| c.thread == id) || self.columns.len() >= MAX_COLUMNS {
            return false;
        }
        let view = open_view(&self.hub, theme, store, id, cx);
        self.columns.push(Column {
            thread: id,
            view,
            owned: true,
        });
        self.ratios = ratios_for(self.columns.len());
        if sync {
            self.publish(cx);
        }
        cx.notify();
        true
    }

    /// Removes the column of `id` (never the last one: the header's "Volver" closes the page).
    pub(crate) fn remove(&mut self, id: ThreadId, cx: &mut Context<Self>) -> bool {
        if self.columns.len() <= 1 {
            return false;
        }
        let Some(ix) = self.columns.iter().position(|c| c.thread == id) else {
            return false;
        };
        let gone = self.columns.remove(ix);
        if gone.owned {
            // Stop listening from the removed copy; the runtime stays open for the thread itself.
            gone.view.update(cx, |v, _| v.release());
        }
        self.ratios = ratios_for(self.columns.len());
        self.publish(cx);
        cx.notify();
        true
    }

    /// Tells the owning tab (and through it the hub) which threads the page shows now.
    fn publish(&self, cx: &mut Context<Self>) {
        let Some(tab) = self.tab.upgrade() else {
            return;
        };
        let ids = self.threads();
        let project = self.project.clone();
        tab.update(cx, |t, cx| t.note_columns_changed(project, ids, cx));
    }

    /// "Volver al chat": the owning tab drops the page and shows its single conversation again.
    fn back_to_chat(&self, cx: &mut Context<Self>) {
        let Some(tab) = self.tab.upgrade() else {
            return;
        };
        tab.update(cx, |t, cx| t.exit_deck(cx));
    }

    /// Focus the composer of the first column (the owning tab was given focus).
    pub fn focus(&self, window: &mut Window, cx: &App) {
        if let Some(c) = self.columns.first() {
            window.focus(&c.view.read(cx).focus_handle(cx));
        }
    }

    fn focus_column(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = self.columns.get(ix) {
            window.focus(&c.view.read(cx).focus_handle(cx));
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        for c in &self.columns {
            c.view.update(cx, |v, cx| v.set_theme(theme, cx));
        }
        cx.notify();
    }

    /// Drops every view that this page created (the owning tab was closed).
    pub(crate) fn release(&mut self, cx: &mut Context<Self>) {
        for c in &self.columns {
            if c.owned {
                c.view.update(cx, |v, _| v.release());
            }
        }
    }

    /// The threads that could still be added (newest first, not already shown).
    fn candidates(&self, cx: &App) -> Vec<ThreadRecord> {
        self.hub
            .read(cx)
            .threads()
            .iter()
            .filter(|t| !self.columns.iter().any(|c| c.thread == t.id))
            .take(40)
            .cloned()
            .collect()
    }

    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let count = self.columns.len();
        let close = IconButton::new("cols-back", &t, Icon::Close)
            .size(26.0)
            .icon_size(14.0)
            .tooltip("Volver a una sola conversación")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.back_to_chat(cx)));
        let pill = Pill::new("cols-mode", &t)
            .icon(Icon::Layout)
            .label("Vista en columnas")
            .active(true)
            .tooltip("Una conversación por columna")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.back_to_chat(cx)));
        let add_picker = self.add_picker(cx);
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(7.0))
            .border_b_1()
            .border_color(c.outline_soft)
            .bg(c.surface_1)
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_sm))
            .text_color(c.muted)
            .child(pill)
            .child(div().child(SharedString::from(format!("{count} de {MAX_COLUMNS}"))))
            .child(div().flex_1())
            .child(add_picker)
            .child(close)
            .into_any_element()
    }

    fn add_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let opened = self.picker;
        let available = !self.candidates(cx).is_empty() && self.columns.len() < MAX_COLUMNS;
        let label = if opened {
            "Añadir…"
        } else {
            "Añadir columna"
        };
        let trigger = GhostButton::new("cols-add", &t, label)
            .icon(Icon::Plus)
            .disabled(!available)
            .tooltip(if self.columns.len() >= MAX_COLUMNS {
                "Máximo 4 columnas"
            } else {
                "Traer otro hilo a una columna"
            })
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.picker = !this.picker;
                cx.notify();
            }));
        let rows: Vec<AnyElement> = if opened {
            self.candidates(cx)
                .into_iter()
                .enumerate()
                .map(|(i, rec)| {
                    let id = rec.id;
                    let title = rec.display_title().to_string();
                    let agent = agent_mark(&rec.agent);
                    menu_row(
                        ("cols-add", i),
                        &t,
                        Some(agent_icon(agent, 16.0, c.muted).into_any_element()),
                        title,
                        None,
                        false,
                        true,
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let store = this.store.clone();
                            let theme = this.theme;
                            if this.add(id, store, theme, true, cx) {
                                this.picker = false;
                                cx.notify();
                            }
                        }),
                    )
                    .block_mouse_except_scroll()
                    .into_any_element()
                })
                .collect()
        } else {
            Vec::new()
        };
        let this = cx.entity();
        Popover::new("cols-add-pop", &t)
            .open(opened)
            .placement(Placement::BottomEnd)
            .width(300.0)
            .padding(6.0)
            .on_dismiss(move |_, cx| {
                this.update(cx, |v, cx| {
                    if v.picker {
                        v.picker = false;
                        cx.notify();
                    }
                });
            })
            .trigger(trigger)
            .child(
                ScrollArea::new("cols-add-scroll", &t)
                    .max_h(px(300.0))
                    .children(rows),
            )
            .into_any_element()
    }

    fn column_header(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let id = self.columns[ix].thread;
        let rec = self.hub.read(cx).thread(id).cloned();
        let title = rec
            .as_ref()
            .map(ThreadRecord::display_title)
            .unwrap_or("Nuevo hilo")
            .to_string();
        let agent = rec.as_ref().map(|r| agent_mark(&r.agent));
        let status = rec.as_ref().and_then(|r| row_status(r.status));
        let mut row = div()
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(7.0))
            .px(px(10.0))
            .py(px(5.0))
            .bg(c.surface_1)
            .border_b_1()
            .border_color(c.outline_soft)
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_sm))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(c.text)
                    .child(SharedString::from(title)),
            );
        if let Some(mark) = agent {
            row = row.child(agent_icon(mark, 14.0, c.muted));
        }
        if let Some(s) = status {
            row = row.child(StatusGlyph::new(&t, s));
        }
        if self.closable && self.columns.len() > 1 {
            row = row.child(
                IconButton::new(format!("col-x-{}", id.0), &t, Icon::Close)
                    .size(22.0)
                    .icon_size(12.0)
                    .passthrough(true)
                    .tooltip("Cerrar esta columna")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.remove(id, cx);
                    })),
            );
        }
        row.into_any_element()
    }

    fn empty_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .text_color(c.muted)
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_md))
            .child(icon(Icon::Layout, 20.0, c.muted))
            .child("No hay columnas abiertas.")
            .child(
                GhostButton::new("cols-empty-back", &t, "Volver al chat")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.back_to_chat(cx))),
            )
            .into_any_element()
    }
}

/// Equal ratios for `n` panes.
fn ratios_for(n: usize) -> Vec<f32> {
    normalize_ratios(&vec![1.0; n.max(1)])
}

impl Render for ColumnsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let c = t.colors;
        let mut root = div().size_full().min_w_0().bg(c.bg).flex().flex_col();
        if self.chrome {
            root = root.child(self.header(cx));
        }
        if self.columns.is_empty() {
            root = root.child(div().flex_1().min_h_0().child(self.empty_body(cx)));
            return root;
        }
        let mut panes: Vec<ResizablePane> = Vec::with_capacity(self.columns.len());
        for ix in 0..self.columns.len() {
            let header = self.column_header(ix, cx);
            let view = self.columns[ix].view.clone();
            let body = div()
                .id(SharedString::from(format!(
                    "column-{}",
                    self.columns[ix].thread.0
                )))
                .size_full()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        this.focus_column(ix, window, cx)
                    }),
                )
                .child(header)
                .child(div().flex_1().min_h_0().min_w_0().child(view));
            panes.push(ResizablePane::new(body).min_ratio(0.1).max_ratio(0.9));
        }
        let shell = cx.entity();
        let on_resize = move |ratios: Vec<f32>, _: &mut Window, cx: &mut App| {
            shell.update(cx, |v, cx| {
                v.ratios = ratios;
                cx.notify();
            });
        };
        let id = SharedString::from(format!("cols-split-{:?}", cx.entity().entity_id()));
        root = root.child(
            div().flex_1().min_h_0().min_w_0().flex().child(
                Resizable::new(id, &t, self.ratios.clone())
                    .direction(SplitDirection::Horizontal)
                    .panes(panes)
                    .on_resize(on_resize),
            ),
        );
        root
    }
}

/// A unified diff as colored monospace lines (theme tokens only; no new SVG icons). Shared with the
/// compare page so both read the same way.
pub(crate) fn diff_block(theme: &Theme, id: &str, text: &str, max_h: f32) -> AnyElement {
    /// Lines beyond this are cut: a huge patch must never build a mountain of elements.
    const MAX_LINES: usize = 3000;
    let c = theme.colors;
    let ty = theme.typography;
    let mut lines: Vec<AnyElement> = Vec::new();
    for (shown, line) in text.lines().enumerate() {
        if shown >= MAX_LINES {
            lines.push(
                div()
                    .text_color(c.muted)
                    .child(format!("… (corte en {MAX_LINES} líneas)"))
                    .into_any_element(),
            );
            break;
        }
        let color = if line.starts_with("+++") || line.starts_with("---") {
            c.muted
        } else if line.starts_with('+') {
            c.success
        } else if line.starts_with('-') {
            c.error
        } else if line.starts_with("@@") {
            c.accent
        } else {
            c.muted
        };
        lines.push(
            div()
                .w_full()
                .text_color(color)
                .child(SharedString::from(line.to_string()))
                .into_any_element(),
        );
    }
    if lines.is_empty() {
        lines.push(
            div()
                .text_color(c.muted)
                .child("Sin cambios.")
                .into_any_element(),
        );
    }
    ScrollArea::new(SharedString::from(format!("diff-{id}")), theme)
        .max_h(px(max_h))
        .p(px(10.0))
        .rounded(px(Radius::MD))
        .bg(c.surface_0)
        .font_family(ty.mono_family)
        .text_size(px(ty.mono_size))
        .children(lines)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_column_set_dedupes_and_caps_at_four() {
        let a = ThreadId(1);
        let b = ThreadId(2);
        let mut set = ColumnSet::new([a, a, b]);
        assert_eq!(set.as_slice(), &[a, b]);
        assert!(set.push(ThreadId(3)));
        assert!(set.push(ThreadId(4)));
        assert!(!set.push(ThreadId(5)), "5th column is refused");
        assert_eq!(set.len(), MAX_COLUMNS);
        assert!(set.is_full());
        assert!(!set.push(ThreadId(3)), "duplicates are refused");
    }

    #[test]
    fn removing_a_column_updates_the_set() {
        let a = ThreadId(7);
        let b = ThreadId(8);
        let mut set = ColumnSet::new([a, b]);
        assert!(set.remove(a));
        assert_eq!(set.as_slice(), &[b]);
        assert!(!set.remove(a), "already gone");
        assert!(!set.is_full());
    }

    #[test]
    fn ratios_are_equal_and_sum_to_one() {
        for n in 1..=MAX_COLUMNS {
            let r = ratios_for(n);
            assert_eq!(r.len(), n);
            let sum: f32 = r.iter().sum();
            assert!((sum - 1.0).abs() < 1e-5, "{r:?}");
            assert!(r.iter().all(|x| (*x - 1.0 / n as f32).abs() < 1e-5));
        }
    }
}
