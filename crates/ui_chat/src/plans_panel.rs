//! "Planes" (`/plans`, `/planes`, the list button of the chat header): a side panel docked on the
//! right of the chat with the plans the agents proposed (`ExitPlanMode`), the ones of this chat or
//! of every thread. A click on a plan opens its thread at that plan. Wide enough chats narrow the
//! conversation to make room (a splitter resizes it); under [`DRAWER_BELOW`] it is a drawer over
//! the conversation instead.
//!
//! The data is [`chat_core::ChatStore::list_plans`], read once off the UI thread when the panel
//! opens and again when an approval or a turn status of any thread changes while it is open; the
//! search field and the tabs only filter that list in memory. Closed, the view does not exist:
//! no task and no subscription outlives it.

use std::time::{SystemTime, UNIX_EPOCH};

use chat_core::{PlanStatus, PlanSummary, ThreadId, ThreadUpdate};
use gpui::{
    AnyElement, App, BoxShadow, ClickEvent, Context, Entity, EventEmitter, IntoElement,
    ListAlignment, ListState, MouseButton, ParentElement, Render, SharedString, Subscription, Task,
    Window, div, list, point, prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::{
    Badge, BadgeSize, BadgeTone, Icon, IconButton, Nav, Resizable, ResizablePane, SegmentedControl,
    SplitDirection, TextField, TextFieldEvent, icon,
};

use crate::hub::ChatHub;

/// Default width of the docked panel.
pub(crate) const PANEL_W: f32 = 340.0;
/// Narrowest and widest the splitter lets the panel get.
const PANEL_MIN_W: f32 = 280.0;
const PANEL_MAX_W: f32 = 560.0;
/// A chat narrower than this (panel included) shows the panel as a drawer over the conversation.
pub(crate) const DRAWER_BELOW: f32 = 720.0;
/// Room the splitter handle takes between the conversation and the panel.
const GUTTER: f32 = 8.0;
const HEADER_H: f32 = 52.0;
const SEARCH_H: f32 = 34.0;
const TABS_H: f32 = 40.0;
const FOOTER_H: f32 = 32.0;
const ROW_H: f32 = 54.0;

/// What the panel asks of the chat that hosts it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PlansPanelEvent {
    /// `Esc`, a click outside, or a plan was picked.
    Close,
    /// Show this plan: open its thread and scroll to it.
    Open(PlanSummary),
}

pub(crate) struct PlansPanel {
    theme: Theme,
    hub: Entity<ChatHub>,
    /// The thread of the chat the panel opened from (`None` on the new-chat screen).
    thread: Option<ThreadId>,
    /// "Todos los planes" instead of "Este chat".
    all_tab: bool,
    input: Entity<TextField>,
    /// Every plan of every thread, newest first; the tabs and the query filter it.
    plans: Vec<PlanSummary>,
    loaded: bool,
    error: Option<String>,
    /// What the current tab and query show.
    shown: Vec<PlanSummary>,
    selected: usize,
    list: ListState,
    task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<PlansPanelEvent> for PlansPanel {}

impl PlansPanel {
    pub(crate) fn new(
        hub: Entity<ChatHub>,
        theme: Theme,
        thread: Option<ThreadId>,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut f = TextField::new(theme, cx)
                .bare()
                .placeholder("Buscar en los planes…");
            f.set_capture_nav(true);
            f
        });
        let subs = vec![
            cx.subscribe(&input, |this, _, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed => this.refilter(cx),
                TextFieldEvent::Submit | TextFieldEvent::SubmitReverse => this.confirm(cx),
                TextFieldEvent::Cancel => cx.emit(PlansPanelEvent::Close),
                TextFieldEvent::Nav(Nav::Up) => this.move_selection(-1, cx),
                TextFieldEvent::Nav(Nav::Down) => this.move_selection(1, cx),
                TextFieldEvent::Nav(Nav::Tab) => this.set_tab(!this.all_tab, cx),
                TextFieldEvent::Blur => {}
            }),
            // A plan appears, is answered or its thread goes away: read the list again.
            cx.subscribe(&hub, |this, _, u: &ThreadUpdate, cx| {
                if u.changed.approvals || u.changed.status || u.changed.list {
                    this.reload(cx);
                }
            }),
        ];
        let mut panel = Self {
            theme,
            hub,
            thread,
            all_tab: thread.is_none(),
            input,
            plans: Vec::new(),
            loaded: false,
            error: None,
            shown: Vec::new(),
            selected: 0,
            list: ListState::new(0, ListAlignment::Top, px(200.0)),
            task: None,
            _subs: subs,
        };
        panel.reload(cx);
        panel
    }

    /// What the current tab and query list (tests).
    #[cfg(test)]
    pub(crate) fn shown(&self) -> &[PlanSummary] {
        &self.shown
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &gpui::App) {
        self.input.read(cx).focus(window);
    }

    /// Reads every plan again (off the UI thread); a newer read replaces an older one.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let store = self.hub.read(cx).store().clone();
        let read = cx.background_spawn(async move { store.list_plans(None, "") });
        self.task = Some(cx.spawn(async move |this, cx| {
            let res = read.await;
            let _ = this.update(cx, |p, cx| {
                p.loaded = true;
                match res {
                    Ok(plans) => {
                        p.error = None;
                        p.plans = plans;
                    }
                    Err(e) => {
                        p.error = Some(format!("No se pudieron leer los planes: {e}"));
                        p.plans.clear();
                    }
                }
                p.refilter(cx);
            });
        }));
    }

    fn set_tab(&mut self, all: bool, cx: &mut Context<Self>) {
        if self.all_tab != all {
            self.all_tab = all;
            self.refilter(cx);
        }
    }

    /// Applies the tab and the query to the loaded plans.
    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).text().to_string();
        let scope = (!self.all_tab).then_some(self.thread);
        self.shown = self
            .plans
            .iter()
            .filter(|p| scope.is_none_or(|s| Some(p.thread_id) == s) && p.matches(&query))
            .cloned()
            .collect();
        self.selected = self.selected.min(self.shown.len().saturating_sub(1));
        let old = self.list.item_count();
        self.list.splice(0..old, self.shown.len());
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.shown.is_empty() {
            return;
        }
        let n = self.shown.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(n) as usize;
        self.list.scroll_to_reveal_item(self.selected);
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(plan) = self.shown.get(self.selected).cloned() {
            cx.emit(PlansPanelEvent::Open(plan));
        }
    }

    /// The text of the empty state for the current tab and query.
    fn empty_text(&self, cx: &gpui::App) -> &'static str {
        let searching = !self.input.read(cx).text().trim().is_empty();
        match (self.all_tab, searching, self.plans.is_empty()) {
            (false, false, _) if !self.plans.iter().any(|p| Some(p.thread_id) == self.thread) => {
                "Este chat aún no tiene planes."
            }
            (true, false, true) => "Todavía no hay planes en ningún chat.",
            _ => "No hay planes que coincidan.",
        }
    }

    fn render_row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let Some(plan) = self.shown.get(ix).cloned() else {
            return div().into_any_element();
        };
        let selected = ix == self.selected;
        let (label, tone) = status_badge(plan.status);
        let age = plan_age(plan.created_ms, now_ms());
        let meta = if self.all_tab {
            format!("{} · {age}", plan.thread_title)
        } else {
            age
        };
        let title = if plan.title.is_empty() {
            "Plan sin título".to_string()
        } else {
            plan.title.clone()
        };
        let picked = plan.clone();
        div()
            .w_full()
            .min_w_0()
            .px(px(6.0))
            .child(
                div()
                    .id(SharedString::from(format!("plan-row-{ix}")))
                    .h(px(ROW_H))
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px(px(10.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(Radius::CONTROL))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(c.surface_3))
                    .hover(move |s| s.bg(c.surface_3))
                    .child(div().flex_none().child(icon(Icon::Stage, 16.0, c.accent)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .text_size(px(ty.ui_size_md))
                                            .text_color(c.text)
                                            .child(SharedString::from(title)),
                                    )
                                    .child(
                                        div().flex_none().child(
                                            Badge::new(&t, format!("v{}", plan.version))
                                                .size(BadgeSize::Sm)
                                                .mono(true),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(ty.ui_size_sm))
                                    .text_color(c.muted)
                                    .child(SharedString::from(meta)),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .child(Badge::new(&t, label).size(BadgeSize::Sm).tone(tone)),
                    )
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(PlansPanelEvent::Open(picked.clone()))
                    })),
            )
            .into_any_element()
    }
}

/// The label and colour of a plan's status pill.
fn status_badge(status: PlanStatus) -> (&'static str, BadgeTone) {
    match status {
        PlanStatus::Pending => ("Pendiente", BadgeTone::Warning),
        PlanStatus::Approved => ("Aprobado", BadgeTone::Success),
        PlanStatus::Refining => ("Refinando", BadgeTone::Accent),
        PlanStatus::Superseded => ("Reemplazado", BadgeTone::Neutral),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn local_date(ms: i64) -> chrono::NaiveDate {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .unwrap_or_else(chrono::Local::now)
        .date_naive()
}

/// `ahora`, `hace 5 min`, `hace 2 h` (today), `ayer`, else the date (`14/03`, with the year when
/// it is not this one).
pub(crate) fn plan_age(created_ms: i64, now_ms: i64) -> String {
    use chrono::Datelike as _;
    let secs = ((now_ms - created_ms).max(0) / 1000) as u64;
    let (day, today) = (local_date(created_ms), local_date(now_ms));
    if secs < 60 {
        "ahora".to_string()
    } else if secs < 3600 {
        format!("hace {} min", secs / 60)
    } else if day >= today {
        format!("hace {} h", secs / 3600)
    } else if Some(day) == today.pred_opt() {
        "ayer".to_string()
    } else if day.year() == today.year() {
        day.format("%d/%m").to_string()
    } else {
        day.format("%d/%m/%Y").to_string()
    }
}

impl Render for PlansPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let empty = self.shown.is_empty();
        let this = cx.entity();
        let tabs = SegmentedControl::new("plans-scope", &t, ["Este chat", "Todos los planes"])
            .selected(usize::from(self.all_tab))
            .compact(true)
            .focusable(false)
            .on_change(move |ix, _, cx| this.update(cx, |p, cx| p.set_tab(ix == 1, cx)));
        let body: AnyElement = if empty {
            let msg: SharedString = match (&self.error, self.loaded) {
                (Some(e), _) => e.clone().into(),
                (None, false) => "Cargando…".into(),
                (None, true) => self.empty_text(cx).into(),
            };
            div()
                .size_full()
                .px(px(16.0))
                .flex()
                .items_center()
                .justify_center()
                .text_center()
                .text_size(px(ty.ui_size_md))
                .text_color(c.muted)
                .child(msg)
                .into_any_element()
        } else {
            div()
                .size_full()
                .pt(px(4.0))
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, ix, _window, cx| this.render_row(ix, cx)),
                    )
                    .size_full(),
                )
                .into_any_element()
        };
        let hints: [(&str, &str); 3] = [("↑↓", "navegar"), ("Enter", "abrir"), ("Esc", "cerrar")];
        div()
            .id("plans-card")
            .debug_selector(|| "plans-panel".to_string())
            .occlude()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(c.surface_1)
            .border_l_1()
            .border_color(c.outline_soft)
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_md))
            .text_color(c.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|_, ev: &gpui::KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.emit(PlansPanelEvent::Close);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .h(px(HEADER_H))
                    .flex_none()
                    .px(px(16.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Planes"),
                    )
                    .child(
                        IconButton::new("plans-close", &t, Icon::Close)
                            .size(28.0)
                            .tooltip("Cerrar (Esc)")
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(PlansPanelEvent::Close)
                            })),
                    ),
            )
            .child(
                div().flex_none().px(px(12.0)).pb(px(8.0)).child(
                    div()
                        .h(px(SEARCH_H))
                        .px(px(10.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .rounded(px(Radius::CONTROL))
                        .bg(c.surface_2)
                        .child(div().flex_none().child(icon(Icon::Search, 14.0, c.muted)))
                        .child(div().flex_1().min_w_0().child(self.input.clone())),
                ),
            )
            .child(
                div()
                    .h(px(TABS_H))
                    .flex_none()
                    .px(px(12.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(tabs),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .mx(px(4.0))
                    .overflow_hidden()
                    .child(body),
            )
            .child(
                div()
                    .h(px(FOOTER_H))
                    .flex_none()
                    .px(px(16.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .children(hints.into_iter().map(|(k, label)| {
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .h(px(18.0))
                                    .px(px(6.0))
                                    .flex()
                                    .items_center()
                                    .rounded(px(Radius::CHIP))
                                    .bg(c.surface_3)
                                    .text_size(px(ty.ui_size_xs))
                                    .text_color(c.text)
                                    .child(k),
                            )
                            .child(label)
                    })),
            )
    }
}

// ---------------------------------------------------------------------------------------------
// The chat side: opening the panel and scrolling to a plan
// ---------------------------------------------------------------------------------------------

/// What a [`crate::ChatView`] keeps for the plans panel.
#[derive(Default)]
pub(crate) struct PlansState {
    /// The open panel (it lives only while open).
    pub panel: Option<Entity<PlansPanel>>,
    sub: Option<Subscription>,
    /// The next paint opens the panel (it needs the window to focus the field).
    pub pending_open: bool,
    /// The next paint closes it (the window gives the focus back to the composer).
    pub pending_close: bool,
    /// Plan version to scroll to once the rows of the thread exist.
    pub reveal: Option<u32>,
    /// Width of the docked panel (`0` = the default), changed by the splitter.
    width: f32,
    /// The last paint laid the panel out beside the conversation (not as a drawer): the chat
    /// zone it measured is then narrower than the room the view has.
    docked: bool,
}

impl PlansState {
    fn width(&self) -> f32 {
        if self.width >= PANEL_MIN_W {
            self.width
        } else {
            PANEL_W
        }
    }
}

impl crate::chat_view::ChatView {
    /// Asks for the panel (`/plans`, the header button): it opens on the next paint, or closes
    /// when it was already open.
    pub(crate) fn request_plans(&mut self, cx: &mut Context<Self>) {
        if self.plans.panel.is_some() {
            self.plans.pending_close = true;
        } else {
            self.plans.pending_open = true;
        }
        cx.notify();
    }

    /// Opens (or refocuses) the panel with the window at hand.
    pub(crate) fn open_plans(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.plans.panel.clone() {
            panel.read(cx).focus(window, cx);
            return;
        }
        let (hub, theme, thread) = (self.hub.clone(), self.theme, self.thread_id());
        let panel = cx.new(|cx| PlansPanel::new(hub, theme, thread, cx));
        self.plans.sub = Some(cx.subscribe_in(
            &panel,
            window,
            |this, _, ev: &PlansPanelEvent, window, cx| match ev {
                PlansPanelEvent::Close => this.close_plans(window, cx),
                PlansPanelEvent::Open(plan) => {
                    let plan = plan.clone();
                    this.close_plans(window, cx);
                    this.open_plan(&plan, cx);
                }
            },
        ));
        panel.read(cx).focus(window, cx);
        self.plans.panel = Some(panel);
        cx.notify();
    }

    /// Closes the panel and gives the focus back to the composer.
    pub(crate) fn close_plans(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.plans.panel.take().is_none() {
            return;
        }
        self.plans.sub = None;
        let handle = gpui::Focusable::focus_handle(self, cx);
        window.focus(&handle);
        cx.notify();
    }

    /// Shows `plan`: here when it is of this thread, else in its own thread's tab.
    fn open_plan(&mut self, plan: &PlanSummary, cx: &mut Context<Self>) {
        if self.thread_id() == Some(plan.thread_id) {
            self.plans.reveal = Some(plan.version);
            self.reveal_plan();
            cx.notify();
        } else {
            let (id, version) = (plan.thread_id, plan.version);
            self.hub
                .update(cx, |h, cx| h.open_thread_at_plan(id, version, cx));
        }
    }

    /// Scroll target for a plan of this thread (a tab that was asked to show it, or a thread the
    /// hub opened for it). Applied now when the rows exist, else when they are built.
    pub(crate) fn show_plan(&mut self, version: u32, cx: &mut Context<Self>) {
        self.plans.reveal = Some(version);
        self.reveal_plan();
        cx.notify();
    }

    /// Scrolls to the pending plan when its row exists; keeps waiting while the rows are empty.
    pub(crate) fn reveal_plan(&mut self) {
        let Some(version) = self.plans.reveal else {
            return;
        };
        if self.rows.is_empty() {
            return;
        }
        self.plans.reveal = None;
        let ix = self.rows.iter().position(
            |r| matches!(&r.kind, crate::rows::RowKind::Plan { version: v, .. } if *v == version),
        );
        if let Some(item_ix) = ix {
            self.list.scroll_to(gpui::ListOffset {
                item_ix,
                offset_in_item: px(0.0),
            });
        }
    }

    /// `main` (the whole chat) with the plans panel when it is open: docked on the right with a
    /// splitter, or as a drawer over `main` when the room is under [`DRAWER_BELOW`].
    pub(crate) fn with_plans_panel(
        &mut self,
        main: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(panel) = self.plans.panel.clone() else {
            self.plans.docked = false;
            return main;
        };
        let t = self.theme;
        let c = t.colors;
        // The room of the whole chat: what `main` measured, plus what the panel took from it.
        let width = self.plans.width();
        let total = self.viewport_w
            + if self.plans.docked {
                width + GUTTER
            } else {
                0.0
            };
        if total < DRAWER_BELOW {
            self.plans.docked = false;
            let w = width.min((total - 48.0).max(PANEL_MIN_W.min(total)));
            return div()
                .size_full()
                .min_w_0()
                .relative()
                .child(main)
                .child(
                    div()
                        .id("plans-drawer")
                        .absolute()
                        .top_0()
                        .right_0()
                        .h_full()
                        .w(px(w))
                        .shadow(vec![BoxShadow {
                            color: gpui::Rgba { a: 0.35, ..c.scrim }.into(),
                            offset: point(px(-8.0), px(0.0)),
                            blur_radius: px(32.0),
                            spread_radius: px(0.0),
                        }])
                        .child(panel),
                )
                .into_any_element();
        }
        self.plans.docked = true;
        let total = total.max(width + GUTTER + 1.0);
        let ratio = (width / total).clamp(0.05, 0.9);
        let min_ratio = (PANEL_MIN_W / total).clamp(0.05, 0.9);
        let max_ratio = (PANEL_MAX_W / total).min(0.6).max(min_ratio);
        let view = cx.entity();
        let on_resize = move |ratios: Vec<f32>, _: &mut Window, cx: &mut App| {
            let Some(&r) = ratios.get(1) else { return };
            let next = (r * total).round().clamp(PANEL_MIN_W, PANEL_MAX_W);
            view.update(cx, |v, cx| {
                if (v.plans.width() - next).abs() > 0.5 {
                    v.plans.width = next;
                    cx.notify();
                }
            });
        };
        div()
            .size_full()
            .min_w_0()
            .flex()
            .child(
                Resizable::new("plans-split", &t, vec![1.0 - ratio, ratio])
                    .direction(SplitDirection::Horizontal)
                    .pane(
                        ResizablePane::new(main)
                            .min_ratio((1.0 - max_ratio).clamp(0.01, 0.99))
                            .max_ratio((1.0 - min_ratio).clamp(0.01, 0.99)),
                    )
                    .pane(
                        ResizablePane::new(panel)
                            .min_ratio(min_ratio)
                            .max_ratio(max_ratio),
                    )
                    .on_resize(on_resize),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    fn ms(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        chrono::Local
            .with_ymd_and_hms(y, mo, d, h, mi, 0)
            .single()
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn ages_read_like_the_rest_of_the_app() {
        let now = ms(2026, 6, 15, 15, 0);
        assert_eq!(plan_age(now - 20_000, now), "ahora");
        assert_eq!(plan_age(now - 5 * 60_000, now), "hace 5 min");
        assert_eq!(plan_age(ms(2026, 6, 15, 12, 0), now), "hace 3 h");
        assert_eq!(plan_age(ms(2026, 6, 14, 23, 0), now), "ayer");
        assert_eq!(plan_age(ms(2026, 3, 2, 9, 0), now), "02/03");
        assert_eq!(plan_age(ms(2025, 12, 31, 9, 0), now), "31/12/2025");
    }

    #[test]
    fn statuses_have_their_spanish_pill() {
        assert_eq!(status_badge(PlanStatus::Pending).0, "Pendiente");
        assert_eq!(status_badge(PlanStatus::Approved).0, "Aprobado");
        assert_eq!(status_badge(PlanStatus::Refining).0, "Refinando");
        assert_eq!(status_badge(PlanStatus::Superseded).0, "Reemplazado");
    }
}
