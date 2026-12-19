//! `AttentionView`: the compact list of what needs you (agent mark, where, why, how long), usable
//! as a popover from the status bar or as a Sidebar / Right panel ([`AttentionPanelProvider`], id
//! `attention`).
//!
//! Zero hidden cost: the elapsed text is refreshed by a tick that only runs while the view is
//! being painted. The tick re-arms itself only if the view was rendered since the previous tick,
//! so a hidden view stops its timer (at most one more wake-up after it disappears) and a visible
//! one ticks every second while some item is under a minute old, every 15 s afterwards.

use std::time::Duration;

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight,
    Hsla, KeyDownEvent, ScrollHandle, SharedString, Subscription, Task, Window, div, prelude::*,
    px,
};
use panel_api::{PanelCtx, PanelId, PanelProvider, PanelZone, WidthClass};
use theme::{Radius, Theme};
use ui_kit::{
    AgentMark, EmptyState, GhostButton, Icon, IconButton, ScrollArea, SectionLabel, TextField,
    TextFieldEvent, agent_icon, icon,
};

use crate::attention::{AttentionId, AttentionItem, AttentionKind, AttentionModel, format_wait};
use crate::tone::{Tone, ink};

/// Panel id (what `layout.right_panel` stores).
pub const PANEL_ID: &str = "attention";

/// Tick while some item is younger than a minute (the text counts seconds).
const FAST_TICK: Duration = Duration::from_secs(1);
/// Tick otherwise (the text counts minutes).
const SLOW_TICK: Duration = Duration::from_secs(15);

/// The list.
pub struct AttentionView {
    model: Entity<AttentionModel>,
    theme: Theme,
    width: WidthClass,
    header: bool,
    /// Painted since the last tick.
    rendered: bool,
    ticking: bool,
    task: Option<Task<()>>,
    ticks: usize,
    /// The queue pane: its scroll position and its focus (PageUp / PageDown / Home / End).
    scroll: ScrollHandle,
    focus: FocusHandle,
    /// The one-line reply box of the item the user is answering.
    reply: Option<(AttentionId, Entity<TextField>)>,
    _reply_sub: Option<Subscription>,
    _observe: Subscription,
}

impl AttentionView {
    pub fn new(
        model: Entity<AttentionModel>,
        theme: Theme,
        width: WidthClass,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&model, |_, _, cx| cx.notify());
        Self {
            model,
            theme,
            width,
            header: true,
            rendered: false,
            ticking: false,
            task: None,
            ticks: 0,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            reply: None,
            _reply_sub: None,
            _observe: observe,
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        cx.notify();
    }

    pub fn set_width_class(&mut self, width: WidthClass, cx: &mut Context<Self>) {
        if self.width != width {
            self.width = width;
            cx.notify();
        }
    }

    /// Shows or hides the "Atención" title (a popover usually brings its own).
    pub fn set_header(&mut self, header: bool, cx: &mut Context<Self>) {
        self.header = header;
        cx.notify();
    }

    /// The scroll position of the queue and its focus handle (tests).
    #[cfg(test)]
    pub(crate) fn scroll_handle(&self) -> ScrollHandle {
        self.scroll.clone()
    }

    #[cfg(test)]
    pub(crate) fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// Whether the elapsed-time timer is armed.
    pub fn tick_active(&self) -> bool {
        self.ticking
    }

    /// Ticks that refreshed the view so far.
    pub fn ticks(&self) -> usize {
        self.ticks
    }

    fn interval(&self, cx: &App) -> Duration {
        let youngest = self
            .model
            .read(cx)
            .items()
            .iter()
            .map(|i| i.since.elapsed())
            .min();
        match youngest {
            Some(age) if age < Duration::from_secs(60) => FAST_TICK,
            _ => SLOW_TICK,
        }
    }

    /// Arms the tick if it is not running and there is something to count.
    fn ensure_ticking(&mut self, cx: &mut Context<Self>) {
        if self.ticking || self.model.read(cx).is_empty() {
            return;
        }
        self.ticking = true;
        self.task = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(wait) = this.update(cx, |v, cx| v.interval(cx)) else {
                    break;
                };
                cx.background_executor().timer(wait).await;
                match this.update(cx, |v, cx| v.on_tick(cx)) {
                    Ok(true) => {}
                    _ => break,
                }
            }
        }));
    }

    /// One tick: refresh if the view was painted since the last one, otherwise stop for good.
    fn on_tick(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.rendered || self.model.read(cx).is_empty() {
            self.ticking = false;
            return false;
        }
        self.rendered = false;
        self.ticks += 1;
        cx.notify();
        true
    }

    fn reason_color(&self, kind: &AttentionKind) -> Hsla {
        let theme = self.theme;
        let c = theme.colors;
        match kind {
            AttentionKind::Approval { .. } => ink(&theme, Tone::Warning),
            AttentionKind::WaitingInput => ink(&theme, Tone::Info),
            AttentionKind::Failed { .. } | AttentionKind::AgentError => c.error.into(),
            AttentionKind::RateLimited => ink(&theme, Tone::Warning),
            AttentionKind::FinishedUnread => ink(&theme, Tone::Info),
            AttentionKind::LongCommandDone => ink(&theme, Tone::Success),
        }
    }

    fn row(
        &mut self,
        item: &AttentionItem,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let compact = self.width == WidthClass::Compact;
        let mark = item
            .agent
            .as_deref()
            .map_or(AgentMark::Unknown, AgentMark::from_name);
        let lead: AnyElement = match (&item.agent, mark) {
            (Some(_), m) => agent_icon(m, 16.0, c.muted).into_any_element(),
            (None, _) => icon(Icon::Terminal, 16.0, c.muted).into_any_element(),
        };
        let kind_color = self.reason_color(&item.kind);
        let meta = self.model.read(cx).meta(item.id.as_ref()).cloned();
        let project = meta.as_ref().and_then(|m| m.project.clone());
        let last_line = meta.as_ref().and_then(|m| m.last_line.clone());
        let unread = self.model.read(cx).is_unread(item.id.as_ref());
        let id = item.id.clone();
        let dismiss_id = item.id.clone();
        let open_id = item.id.clone();
        let approve_id = item.id.clone();
        let reject_id = item.id.clone();
        let read_id = item.id.clone();
        let reply_id = item.id.clone();
        let elapsed = SharedString::from(format_wait(item.since.elapsed().as_secs()));
        let is_approval = matches!(&item.kind, AttentionKind::Approval { .. });
        let replying = self
            .reply
            .as_ref()
            .is_some_and(|(rid, _)| rid.as_ref() == item.id.as_ref());

        let mut actions = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(2.0))
            .pt(px(2.0));
        if is_approval {
            let approve = GhostButton::new(format!("inbox-ok-{}", item.id), &theme, "Aprobar")
                .passthrough(true)
                .tooltip("Permitir esta acción del agente")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model.update(cx, |m, cx| m.approve(approve_id.as_ref(), cx));
                    cx.stop_propagation();
                }));
            let reject = GhostButton::new(format!("inbox-no-{}", item.id), &theme, "Rechazar")
                .passthrough(true)
                .tooltip("Denegar esta acción del agente")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model.update(cx, |m, cx| m.reject(reject_id.as_ref(), cx));
                    cx.stop_propagation();
                }));
            actions = actions.child(approve).child(reject);
        }
        let reply_label = if replying { "Cerrar" } else { "Responder" };
        actions = actions.child(
            GhostButton::new(format!("inbox-reply-{}", item.id), &theme, reply_label)
                .passthrough(true)
                .tooltip("Enviar una línea a este hilo")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_reply(reply_id.clone(), window, cx);
                    cx.stop_propagation();
                })),
        );
        actions = actions.child(
            GhostButton::new(format!("inbox-open-{}", item.id), &theme, "Abrir")
                .passthrough(true)
                .tooltip("Ir al hilo o la pestaña")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model.update(cx, |m, cx| m.jump(open_id.as_ref(), cx));
                    cx.stop_propagation();
                })),
        );
        if unread && !item.kind.is_blocking() {
            actions = actions.child(
                GhostButton::new(format!("inbox-read-{}", item.id), &theme, "Marcar leído")
                    .passthrough(true)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.model.update(cx, |m, cx| m.mark_read(read_id.as_ref(), cx));
                        cx.stop_propagation();
                    })),
            );
        }

        let mut main = div()
            .debug_selector({
                let sel = format!("attention-main-{}", item.id);
                move || sel.clone()
            })
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
            div()
                .w_full()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_md))
                .text_color(c.text)
                .child(item.owner_label.clone()),
        );
        // Reason badge + project.
        main = main.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    // Shrinks (ellipsis) before it pushes the card wider: the tool name of an
                    // approval has no length limit.
                    div()
                        .debug_selector({
                            let sel = format!("attention-kind-{}", item.id);
                            move || sel.clone()
                        })
                        .flex_shrink()
                        .min_w_0()
                        .max_w_full()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(Radius::CHIP))
                        .bg(c.surface_3)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(kind_color)
                        .child(SharedString::from(item.kind.text())),
                )
                .when_some(project, |d, project| {
                    d.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child(SharedString::from(format!("· {project}"))),
                    )
                }),
        );
        if let Some(detail) = item.kind.detail().filter(|_| !compact) {
            main = main.child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_family(ty.mono_family)
                    .text_size(px(11.5))
                    .text_color(c.muted)
                    .child(SharedString::from(detail.to_owned())),
            );
        }
        if let Some(line) = last_line.filter(|_| !compact) {
            main = main.child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(line),
            );
        }
        main = main.child(actions);
        if replying
            && let Some((_, field)) = &self.reply
        {
            main = main.child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .pt(px(4.0))
                    .child(field.clone()),
            );
        }

        div()
            .id(SharedString::from(format!("attention-row-{}", item.id)))
            .debug_selector({
                let sel = format!("attention-row-{}", item.id);
                move || sel.clone()
            })
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .min_h(px(if compact { 44.0 } else { 52.0 }))
            .px(px(10.0))
            .py(px(6.0))
            .flex()
            .flex_row()
            .items_start()
            .gap(px(10.0))
            .rounded(px(Radius::PILL))
            .cursor_pointer()
            .hover(move |s| s.bg(c.surface_2))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.model.update(cx, |m, cx| m.jump(&id, cx));
            }))
            .child(div().flex_none().child(lead))
            .child(main)
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(elapsed),
            )
            .child(
                IconButton::new(format!("attention-x-{}", item.id), &theme, Icon::Close)
                    .size(24.0)
                    .icon_size(12.0)
                    // A row inside the scrolling list: the wheel must keep working over the button.
                    .passthrough(true)
                    .tooltip("Descartar")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.model.update(cx, |m, cx| m.dismiss(&dismiss_id, cx));
                        cx.stop_propagation();
                    })),
            )
            .into_any_element()
    }

    /// Opens (or closes) the one-line reply box of `id`.
    fn toggle_reply(&mut self, id: AttentionId, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .reply
            .as_ref()
            .is_some_and(|(rid, _)| rid.as_ref() == id.as_ref())
        {
            self.reply = None;
            self._reply_sub = None;
            cx.notify();
            return;
        }
        let theme = self.theme;
        let field = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Responder…")
                .font_size(theme.typography.ui_size_sm)
        });
        let focus = field.read(cx).focus_handle(cx);
        let reply_id = id.clone();
        self._reply_sub = Some(cx.subscribe(
            &field,
            move |this, field, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Submit => {
                    let text = field.read(cx).text().to_string();
                    this.model
                        .update(cx, |m, cx| m.reply(reply_id.as_ref(), text, cx));
                    this.reply = None;
                    this._reply_sub = None;
                    cx.notify();
                }
                TextFieldEvent::Cancel => {
                    this.reply = None;
                    this._reply_sub = None;
                    cx.notify();
                }
                _ => {}
            },
        ));
        window.focus(&focus);
        self.reply = Some((id, field));
        cx.notify();
    }
}

impl Render for AttentionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.rendered = true;
        self.ensure_ticking(cx);
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let items: Vec<AttentionItem> = self.model.read(cx).items().into_iter().cloned().collect();

        let mut rows = div()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .px(px(6.0))
            .pb(px(8.0));
        if items.is_empty() {
            rows = rows.child(
                EmptyState::new(&theme, "Nadie te está esperando")
                    .icon(Icon::Check)
                    .padding_y(24.0),
            );
        }
        for item in &items {
            rows = rows.child(self.row(item, window, cx));
        }
        let list = ScrollArea::new("attention-list", &theme)
            .track_scroll(self.scroll.clone())
            .flex_1()
            .min_h_0()
            .child(rows);

        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.modifiers == gpui::Modifiers::none()
                    && ui_kit::scroll_by_key(
                        &this.scroll,
                        &ev.keystroke.key,
                        ev.keystroke.modifiers,
                        ui_kit::ScrollAxis::Vertical,
                    )
                {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .rounded(px(Radius::MD))
            .font_family(ty.ui_family)
            .text_color(c.text)
            .when(self.header, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px(px(16.0))
                        .pt(px(14.0))
                        .pb(px(8.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(SectionLabel::new(&theme, "Atención"))
                        .when(!items.is_empty(), |d| {
                            d.child(
                                div()
                                    .h(px(18.0))
                                    .min_w(px(18.0))
                                    .px(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(9.0))
                                    .bg(c.surface_3)
                                    .text_size(px(ty.ui_size_xs))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c.text)
                                    .child(SharedString::from(items.len().to_string())),
                            )
                        }),
                )
            })
            .child(list)
    }
}

/// `PanelProvider` `"attention"` (Sidebar | Right): the queue as a panel. Build the popover version
/// with [`AttentionView::new`] directly.
pub struct AttentionPanelProvider {
    model: Entity<AttentionModel>,
}

impl AttentionPanelProvider {
    pub fn new(model: Entity<AttentionModel>) -> Self {
        Self { model }
    }
}

impl PanelProvider for AttentionPanelProvider {
    fn id(&self) -> PanelId {
        PanelId::new(PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "Atención".into()
    }

    fn icon(&self) -> Icon {
        Icon::Attention
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[PanelZone::Sidebar, PanelZone::Right]
    }

    fn build(&self, ctx: PanelCtx, _window: &mut Window, cx: &mut App) -> AnyView {
        let model = self.model.clone();
        cx.new(|cx| AttentionView::new(model, ctx.theme, ctx.width_class, cx))
            .into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut App,
    ) -> bool {
        match view.clone().downcast::<AttentionView>() {
            Ok(v) => {
                v.update(cx, |v, cx| {
                    v.set_theme(ctx.theme, cx);
                    v.set_width_class(ctx.width_class, cx);
                });
                true
            }
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attention::{AttentionItem, FocusTarget};
    use gpui::TestAppContext;
    use std::time::Instant;

    fn waiting(id: &str, age: u64) -> AttentionItem {
        AttentionItem {
            id: id.to_string().into(),
            owner_label: format!("tab {id}").into(),
            agent: Some("claude".into()),
            kind: AttentionKind::WaitingInput,
            since: Instant::now() - Duration::from_secs(age),
            focus_target: FocusTarget::new(id.to_string()),
        }
    }

    fn setup(
        cx: &mut TestAppContext,
    ) -> (
        Entity<AttentionModel>,
        Entity<AttentionView>,
        &mut gpui::VisualTestContext,
    ) {
        let model = cx.new(|_| AttentionModel::new());
        let m = model.clone();
        let (view, vcx) = cx.add_window_view(move |_, cx| {
            AttentionView::new(m, Theme::dark(), WidthClass::Regular, cx)
        });
        (model, view, vcx)
    }

    #[gpui::test]
    fn no_timer_when_nothing_to_count(cx: &mut TestAppContext) {
        let (_model, view, vcx) = setup(cx);
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| {
            assert!(!v.tick_active(), "empty queue: no timer")
        });
        vcx.executor().advance_clock(Duration::from_secs(120));
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| assert_eq!(v.ticks(), 0));
    }

    #[gpui::test]
    fn ticks_every_second_while_visible_then_stops_when_hidden(cx: &mut TestAppContext) {
        let (model, view, vcx) = setup(cx);
        model.update(vcx, |m, cx| m.upsert(waiting("a", 5), cx));
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| {
            assert!(v.tick_active(), "visible + item: ticking")
        });

        // Visible: every second refreshes the view (render marks it painted again).
        for _ in 0..3 {
            vcx.executor().advance_clock(Duration::from_millis(1_100));
            vcx.run_until_parked();
        }
        let visible_ticks = view.read_with(vcx, |v, _| v.ticks());
        assert!(visible_ticks >= 3, "ticks while visible: {visible_ticks}");

        // Hidden: nothing paints the view any more. The next tick stops the timer for good.
        view.update(vcx, |v, _| v.rendered = false);
        vcx.executor().advance_clock(Duration::from_millis(1_100));
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| {
            assert!(!v.tick_active(), "hidden: timer stopped")
        });
        let after = view.read_with(vcx, |v, _| v.ticks());
        vcx.executor().advance_clock(Duration::from_secs(60));
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| {
            assert_eq!(v.ticks(), after, "no more ticks while hidden")
        });
    }

    #[gpui::test]
    fn a_view_that_is_never_painted_never_ticks(cx: &mut TestAppContext) {
        let model = cx.new(|_| AttentionModel::new());
        let m = model.clone();
        let view = cx.new(|cx| AttentionView::new(m, Theme::dark(), WidthClass::Compact, cx));
        model.update(cx, |m, cx| m.upsert(waiting("a", 5), cx));
        cx.executor().advance_clock(Duration::from_secs(30));
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert!(!v.tick_active());
            assert_eq!(v.ticks(), 0);
        });
    }

    #[gpui::test]
    fn old_items_use_the_slow_tick(cx: &mut TestAppContext) {
        let (model, view, vcx) = setup(cx);
        model.update(vcx, |m, cx| m.upsert(waiting("old", 600), cx));
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| assert!(v.tick_active()));
        vcx.executor().advance_clock(Duration::from_secs(5));
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| {
            assert_eq!(v.ticks(), 0, "no 1 s tick when the text counts minutes")
        });
        vcx.executor().advance_clock(Duration::from_secs(11));
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| assert!(v.ticks() >= 1));
    }

    #[gpui::test]
    fn the_timer_stops_when_the_queue_empties(cx: &mut TestAppContext) {
        let (model, view, vcx) = setup(cx);
        model.update(vcx, |m, cx| m.upsert(waiting("a", 5), cx));
        vcx.run_until_parked();
        model.update(vcx, |m, cx| {
            m.remove("a", cx);
        });
        vcx.executor().advance_clock(Duration::from_millis(1_100));
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| assert!(!v.tick_active()));
    }

    #[gpui::test]
    fn the_queue_scrolls_with_the_wheel_even_over_a_dismiss_button(cx: &mut TestAppContext) {
        use ui_kit::testing::bounds_of;
        let (model, view, vcx) = setup(cx);
        model.update(vcx, |m, cx| {
            for i in 0..30 {
                m.upsert(waiting(&format!("q{i:02}"), 5), cx);
            }
        });
        vcx.run_until_parked();
        let scroll = view.read_with(vcx, |v, _| v.scroll_handle());
        let max = scroll.max_offset().height;
        assert!(max > gpui::px(0.0), "30 items do not fit: {max:?}");

        let first = model.read_with(vcx, |m, _| m.items()[0].id.to_string());
        let button = bounds_of(vcx, &format!("attention-x-{first}")).expect("dismiss button");
        vcx.simulate_event(gpui::ScrollWheelEvent {
            position: button.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.0), gpui::px(-100_000.0))),
            ..Default::default()
        });
        vcx.run_until_parked();
        assert_eq!(
            scroll.offset().y,
            -max,
            "the wheel over a button still scrolls"
        );
    }

    #[gpui::test]
    fn page_keys_scroll_the_queue_when_it_has_the_focus(cx: &mut TestAppContext) {
        use ui_kit::testing::press;
        let (model, view, vcx) = setup(cx);
        model.update(vcx, |m, cx| {
            for i in 0..30 {
                m.upsert(waiting(&format!("q{i:02}"), 5), cx);
            }
        });
        vcx.run_until_parked();
        let scroll = view.read_with(vcx, |v, _| v.scroll_handle());
        let focus = view.read_with(vcx, |v, _| v.focus_handle());
        vcx.update(|window, _| focus.focus(window));
        press(vcx, "pagedown");
        assert!(
            scroll.offset().y < gpui::px(0.0),
            "PageDown scrolls the queue"
        );
        press(vcx, "home");
        assert_eq!(scroll.offset().y, gpui::px(0.0));
    }

    #[gpui::test]
    fn very_long_texts_stay_inside_the_row_and_the_row_inside_the_panel(cx: &mut TestAppContext) {
        use crate::attention::InboxMeta;
        use ui_kit::testing::bounds_of;
        let (model, _view, vcx) = setup(cx);
        let width = 300.0_f32;
        vcx.simulate_resize(gpui::size(px(width), px(700.0)));
        let long = "x".repeat(400);
        let path = "C:\\Users\\venta\\Desktop\\Terminal\\crates\\ui_review\\src\\a_very_long_unbroken_path_name.rs";
        for (i, kind) in [
            AttentionKind::Approval {
                tool: long.clone(),
                detail: format!("rm -rf {long} && {path}"),
            },
            AttentionKind::WaitingInput,
            AttentionKind::Failed { exit_code: 137 },
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("long{i}");
            let mut item = waiting(&id, 5);
            item.owner_label = format!("{long} · {path}").into();
            item.kind = kind;
            model.update(vcx, |m, cx| {
                m.upsert(item, cx);
                m.set_meta(
                    &id,
                    InboxMeta {
                        project: Some(long.clone().into()),
                        last_line: Some(format!("{path} {long}").into()),
                        unread: true,
                    },
                    cx,
                );
            });
        }
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        for i in 0..3 {
            let row = bounds_of(vcx, &format!("attention-row-long{i}")).expect("row bounds");
            assert!(
                row.left() >= px(0.0) && row.right() <= px(width + 0.5),
                "row {i} escaped the panel 0..{width}: {row:?}"
            );
            let main = bounds_of(vcx, &format!("attention-main-long{i}")).expect("main bounds");
            let kind = bounds_of(vcx, &format!("attention-kind-long{i}")).expect("kind bounds");
            assert!(
                kind.right() <= main.right() + px(0.5) && kind.left() >= main.left() - px(0.5),
                "the reason badge {i} spills out of the text column: {kind:?} vs {main:?}"
            );
            assert!(main.right() <= row.right(), "text column {i} overflows its row");
            let x = bounds_of(vcx, &format!("attention-x-long{i}")).expect("dismiss bounds");
            assert!(
                x.right() <= row.right() + px(0.5),
                "dismiss button {i} pushed out of its row: {x:?} vs {row:?}"
            );
        }
    }

    #[gpui::test]
    fn the_provider_declares_zones_and_id(cx: &mut TestAppContext) {
        let model = cx.new(|_| AttentionModel::new());
        let p = AttentionPanelProvider::new(model);
        assert_eq!(p.id(), PanelId::new("attention"));
        assert_eq!(p.allowed_zones(), &[PanelZone::Sidebar, PanelZone::Right]);
        assert_eq!(p.title().as_ref(), "Atención");
    }
}
