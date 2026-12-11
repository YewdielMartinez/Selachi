//! Scheduled messages: the app's single writer of the schedule list and its one timer.
//!
//! * The list lives in the gpui global [`ui_chat::ScheduleGlobal`] (a [`store::Schedules`], saved to
//!   `scheduled.json`); the shell is the only writer, chat views read it for their chip.
//! * One [`Task`] waits for the next deadline (never a poll): while nothing is pending there is no
//!   timer at all. The wait is cut into [`MAX_WAIT`] slices so a machine that slept wakes up
//!   comparing against the wall clock, not against a timer that did not tick during the sleep.
//! * Schedules that came due while the app was closed are marked `Expired` at startup and a hint
//!   offers "Enviar ahora" / "Descartar": they are **never** sent on their own (they spend tokens).
//!   Terminal destinations do not survive a restart (the shell is gone): they become "sin destino".
//! * A destination that disappeared (thread deleted, tab closed) leaves the schedule as "sin
//!   destino" in the list: it is never lost silently.

use std::time::Duration;

use chat_core::ThreadId;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable, Hsla, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, SharedString, Subscription, Task, Window, div,
    prelude::*, px,
};
use panel_api::TabModel;
use store::{Destination, Schedule, ScheduleState};
use theme::Radius;
use ui_kit::{Button, Card, CardTone, Icon, TextArea, TextField, TextFieldEvent, icon};

use super::AppShell;
use crate::hint::{Hint, HintAction};
use crate::terminal_tab::TerminalTab;

/// Longest single wait of the timer (see the module doc).
const MAX_WAIT: Duration = Duration::from_secs(10 * 60);

/// The schedule list held in the gpui global (the shell is its single writer).
fn sched_global(cx: &App) -> &store::Schedules {
    &cx.global::<ui_chat::ScheduleGlobal>().0
}

/// Everything the shell keeps for scheduled messages.
pub(super) struct Sched {
    timer: Option<Task<()>>,
    /// The wall clock (unix ms). A field so tests can drive time.
    pub(super) now: fn() -> i64,
    /// The "Programar mensaje" dialog, when open.
    pub(super) dialog: Option<ScheduleDialog>,
    /// The "Mensajes programados" list is open.
    pub(super) list: bool,
    /// Focus of the list overlay (it needs one to hear `Esc`).
    list_focus: FocusHandle,
}

impl Sched {
    pub(super) fn new(list_focus: FocusHandle) -> Self {
        Self {
            timer: None,
            now: store::now_ms,
            dialog: None,
            list: false,
            list_focus,
        }
    }

    /// Whether the single timer is armed (tests).
    #[cfg(test)]
    pub(super) fn armed(&self) -> bool {
        self.timer.is_some()
    }
}

/// The "Programar mensaje" dialog: a new message for `target`, or the edit of schedule `editing`.
pub(super) struct ScheduleDialog {
    target: Destination,
    editing: Option<u64>,
    pub(super) text: Entity<TextArea>,
    pub(super) time: Entity<TextField>,
    /// A line under the form (message empty, time not understood).
    pub(super) error: Option<&'static str>,
    _subs: Vec<Subscription>,
}

/// What a delivery attempt came to.
enum Delivery {
    Sent,
    /// The destination no longer exists.
    NoDestination,
}

impl AppShell {
    fn sched_now(&self) -> i64 {
        (self.sched.now)()
    }

    // -----------------------------------------------------------------------------------
    // Startup
    // -----------------------------------------------------------------------------------

    pub(super) fn init_scheduler(&mut self, cx: &mut Context<Self>) {
        // The app sets the global at startup; a host that did not (tests) gets the default list.
        if !cx.has_global::<ui_chat::ScheduleGlobal>() {
            cx.set_global(ui_chat::ScheduleGlobal(store::Schedules::open_default()));
        }
        let now = self.sched_now();
        let (expired, orphaned) = {
            let mut file = sched_global(cx).lock();
            let result = store::reconcile_on_start(file.schedules_mut(), now);
            if result != (0, 0) {
                let _ = file.save();
            }
            result
        };
        if expired > 0 {
            let text = if expired == 1 {
                "1 mensaje programado venció mientras Selachi estaba cerrado".to_string()
            } else {
                format!("{expired} mensajes programados vencieron mientras Selachi estaba cerrado")
            };
            let hint = if expired == 1 {
                Hint::text(text).with_action("Enviar ahora", HintAction::SendExpiredSchedules)
            } else {
                Hint::text(text).with_action("Revisar", HintAction::OpenSchedules)
            };
            self.show_hint(
                hint.with_secondary("Descartar", HintAction::DiscardExpiredSchedules),
                cx,
            );
        } else if orphaned > 0 {
            self.show_hint(
                Hint::text("Hay mensajes programados sin destino (la terminal se cerró)")
                    .with_action("Revisar", HintAction::OpenSchedules),
                cx,
            );
        }
        self.arm_scheduler(cx);
    }

    // -----------------------------------------------------------------------------------
    // The timer: one task, until the next deadline
    // -----------------------------------------------------------------------------------

    fn arm_scheduler(&mut self, cx: &mut Context<Self>) {
        let deadline = store::next_deadline(sched_global(cx).lock().schedules());
        let Some(at) = deadline else {
            self.sched.timer = None;
            return;
        };
        let wait = Duration::from_millis((at - self.sched_now()).max(0) as u64).min(MAX_WAIT);
        self.sched.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |shell, cx| shell.fire_due(cx));
        }));
    }

    /// The timer woke up: deliver whatever is due by the wall clock, then re-arm.
    fn fire_due(&mut self, cx: &mut Context<Self>) {
        let now = self.sched_now();
        let due: Vec<Schedule> = {
            let file = sched_global(cx).lock();
            store::due_indexes(file.schedules(), now)
                .into_iter()
                .map(|i| file.schedules()[i].clone())
                .collect()
        };
        for schedule in due {
            self.deliver(&schedule, cx);
        }
        self.arm_scheduler(cx);
    }

    // -----------------------------------------------------------------------------------
    // Writing and delivering
    // -----------------------------------------------------------------------------------

    /// Persists a schedule and re-arms the timer.
    fn push_schedule(
        &mut self,
        destination: Destination,
        text: String,
        at_ms: i64,
        cx: &mut Context<Self>,
    ) {
        {
            let mut file = sched_global(cx).lock();
            let id = file.next_id();
            let _ = file.push(Schedule::new(
                id,
                destination,
                text,
                at_ms,
                self.sched_now(),
            ));
        }
        self.schedules_changed(cx);
    }

    /// A chat composer scheduled a message ([`ui_chat::ChatEvent::Schedule`]).
    pub(super) fn schedule_chat(
        &mut self,
        thread: ThreadId,
        text: String,
        at_ms: i64,
        cx: &mut Context<Self>,
    ) {
        self.push_schedule(
            Destination::Chat {
                thread_id: thread.0,
            },
            text,
            at_ms,
            cx,
        );
        let when = store::format_when(at_ms, self.sched_now());
        self.show_hint(Hint::text(format!("Mensaje programado · {when}")), cx);
    }

    /// A terminal message scheduled from the dialog.
    pub(super) fn schedule_terminal(
        &mut self,
        tab_id: u64,
        text: String,
        at_ms: i64,
        cx: &mut Context<Self>,
    ) {
        self.push_schedule(Destination::Terminal { tab_id }, text, at_ms, cx);
        let when = store::format_when(at_ms, self.sched_now());
        self.show_hint(Hint::text(format!("Mensaje programado · {when}")), cx);
    }

    /// The list changed under the timer and the chat chips.
    fn schedules_changed(&mut self, cx: &mut Context<Self>) {
        self.arm_scheduler(cx);
        if let Some(hub) = self.chat.read(cx).hub() {
            hub.update(cx, |h, cx| h.notify_schedules(cx));
        }
        self.refresh(cx);
    }

    /// Delivers one schedule to its destination and records the outcome.
    fn deliver(&mut self, schedule: &Schedule, cx: &mut Context<Self>) -> Delivery {
        let outcome = match &schedule.destination {
            Destination::Terminal { tab_id } => match self.terminal_tab(*tab_id) {
                Some(tab) => {
                    tab.update(cx, |t, cx| {
                        t.input_as(&schedule.text, true, term_core::CommandOrigin::Agent, cx)
                    });
                    Delivery::Sent
                }
                None => Delivery::NoDestination,
            },
            Destination::Chat { thread_id } => {
                if self.send_to_thread(*thread_id, &schedule.text, cx) {
                    Delivery::Sent
                } else {
                    Delivery::NoDestination
                }
            }
        };
        let state = match outcome {
            Delivery::Sent => ScheduleState::Sent,
            Delivery::NoDestination => ScheduleState::Orphan,
        };
        self.set_schedule_state(schedule.id, state, cx);
        let label = self.destination_label(&schedule.destination, cx);
        self.show_hint(
            Hint::text(match outcome {
                Delivery::Sent => format!("Mensaje programado enviado a {label}"),
                Delivery::NoDestination => {
                    format!("No se envió el mensaje programado: {label} ya no existe")
                }
            }),
            cx,
        );
        self.schedules_changed(cx);
        outcome
    }

    fn send_to_thread(&self, thread_id: i64, text: &str, cx: &App) -> bool {
        let Some(hub) = self.chat.read(cx).hub() else {
            return false;
        };
        let store = hub.read(cx).store().clone();
        match store.open(ThreadId(thread_id)) {
            Ok(rt) => rt.send(text, Vec::new()).is_ok(),
            Err(_) => false,
        }
    }

    fn set_schedule_state(&self, id: u64, state: ScheduleState, cx: &App) {
        let mut file = sched_global(cx).lock();
        if let Some(s) = file.schedules_mut().iter_mut().find(|s| s.id == id) {
            s.state = state;
        }
        let _ = file.save();
    }

    fn schedule_by_id(&self, id: u64, cx: &App) -> Option<Schedule> {
        sched_global(cx)
            .lock()
            .schedules()
            .iter()
            .find(|s| s.id == id)
            .cloned()
    }

    pub(super) fn terminal_tab(&self, tab_id: u64) -> Option<Entity<TerminalTab>> {
        self.tabs.iter().find_map(|t| {
            (t.handle.id().as_u64() == tab_id)
                .then(|| t.handle.downcast::<TerminalTab>())
                .flatten()
        })
    }

    /// Whether the destination of `schedule` can still receive it right now.
    fn destination_exists(&self, dest: &Destination, cx: &App) -> bool {
        match dest {
            Destination::Terminal { tab_id } => self.terminal_tab(*tab_id).is_some(),
            // A thread leaves the database only when it is deleted; the hub's list is what the
            // sidebar shows, so it is the cheap and consistent check.
            Destination::Chat { thread_id } => self
                .chat
                .read(cx)
                .hub()
                .is_some_and(|h| h.read(cx).thread(ThreadId(*thread_id)).is_some()),
        }
    }

    fn destination_label(&self, dest: &Destination, cx: &App) -> String {
        match dest {
            Destination::Terminal { tab_id } => self
                .terminal_tab(*tab_id)
                .map(|t| format!("la terminal «{}»", t.read(cx).title(cx)))
                .unwrap_or_else(|| "la terminal".to_string()),
            Destination::Chat { thread_id } => self
                .chat
                .read(cx)
                .hub()
                .and_then(|h| {
                    h.read(cx)
                        .thread(ThreadId(*thread_id))
                        .map(|r| format!("el chat «{}»", r.display_title()))
                })
                .unwrap_or_else(|| "el chat".to_string()),
        }
    }

    // -----------------------------------------------------------------------------------
    // The list: Enviar ahora / Editar / Cancelar
    // -----------------------------------------------------------------------------------

    pub(super) fn open_schedule_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sched.list = true;
        window.focus(&self.sched.list_focus);
        self.refresh(cx);
    }

    fn close_schedule_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.sched.list) {
            self.focus_active(window, cx);
            self.refresh(cx);
        }
    }

    fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(slot) = self.active_id().and_then(|id| self.slot(id)) {
            slot.handle.focus(window, cx);
        }
    }

    /// "Cancelar" / "Descartar": the schedule is removed for good.
    fn cancel_schedule(&mut self, id: u64, cx: &mut Context<Self>) {
        let _ = sched_global(cx).lock().remove(id);
        self.schedules_changed(cx);
    }

    /// "Enviar ahora" (also for the ones that came due while closed).
    fn send_schedule_now(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(schedule) = self.schedule_by_id(id, cx) else {
            return;
        };
        // A double click must not send it twice.
        if matches!(
            schedule.state,
            ScheduleState::Pending | ScheduleState::Expired
        ) {
            self.deliver(&schedule, cx);
        }
    }

    /// Hint "Enviar ahora": every schedule that came due while the app was closed.
    pub(super) fn send_expired_schedules(&mut self, cx: &mut Context<Self>) {
        for id in self.expired_ids(cx) {
            self.send_schedule_now(id, cx);
        }
    }

    /// Hint "Descartar": drop every schedule that came due while the app was closed.
    pub(super) fn discard_expired_schedules(&mut self, cx: &mut Context<Self>) {
        for id in self.expired_ids(cx) {
            self.cancel_schedule(id, cx);
        }
    }

    fn expired_ids(&self, cx: &App) -> Vec<u64> {
        sched_global(cx)
            .lock()
            .schedules()
            .iter()
            .filter(|s| s.state == ScheduleState::Expired)
            .map(|s| s.id)
            .collect()
    }

    // -----------------------------------------------------------------------------------
    // The dialog "Programar mensaje…"
    // -----------------------------------------------------------------------------------

    /// Palette: "Programar mensaje en esta terminal…" (a chat tab in front schedules for its
    /// thread instead).
    pub(super) fn open_schedule_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = if let Some(tab) = self.active_terminal() {
            Destination::Terminal {
                tab_id: tab.entity_id().as_u64(),
            }
        } else if let Some(thread) = self
            .active_chat_tab(cx)
            .and_then(|c| c.read(cx).thread_id())
        {
            Destination::Chat {
                thread_id: thread.0,
            }
        } else {
            self.show_hint(
                Hint::text("Abre una terminal o un chat para programarle un mensaje"),
                cx,
            );
            return;
        };
        self.open_schedule_dialog(target, None, window, cx);
    }

    /// "Editar": the dialog with the message of `id` (its time is asked again).
    pub(super) fn edit_schedule(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.schedule_by_id(id, cx) else {
            return;
        };
        self.sched.list = false;
        self.open_schedule_dialog(s.destination.clone(), Some(s), window, cx);
    }

    pub(super) fn open_schedule_dialog(
        &mut self,
        target: Destination,
        editing: Option<Schedule>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let theme = self.theme;
        let text = cx.new(|cx| {
            TextArea::area(theme, cx)
                .bare()
                .lines(2, 6)
                .placeholder("Mensaje a enviar…")
        });
        let time = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("14:30 · en 30 min · mañana 9:00")
        });
        if let Some(s) = &editing {
            text.update(cx, |t, cx| t.set_text(&s.text, cx));
        }
        let focus = text.read(cx).focus_handle(cx);
        fn on_event(
            this: &mut AppShell,
            ev: &TextFieldEvent,
            window: &mut Window,
            cx: &mut Context<AppShell>,
        ) {
            match ev {
                TextFieldEvent::Submit => this.dialog_submit(None, window, cx),
                TextFieldEvent::Cancel => this.dialog_close(window, cx),
                TextFieldEvent::Changed => {
                    if let Some(d) = &mut this.sched.dialog
                        && d.error.take().is_some()
                    {
                        cx.notify();
                    }
                }
                _ => {}
            }
        }
        let subs = vec![
            cx.subscribe_in(&text, window, |this, _, ev: &TextFieldEvent, window, cx| {
                on_event(this, ev, window, cx)
            }),
            cx.subscribe_in(&time, window, |this, _, ev: &TextFieldEvent, window, cx| {
                on_event(this, ev, window, cx)
            }),
        ];
        self.sched.dialog = Some(ScheduleDialog {
            target,
            editing: editing.as_ref().map(|s| s.id),
            text,
            time,
            error: None,
            _subs: subs,
        });
        window.focus(&focus);
        self.refresh(cx);
    }

    fn dialog_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sched.dialog.take().is_some() {
            self.focus_active(window, cx);
            self.refresh(cx);
        }
    }

    /// Schedules (or re-schedules) the dialog's message. `expr` is a quick time ("en 1 h"); `None`
    /// reads the time field.
    pub(super) fn dialog_submit(
        &mut self,
        expr: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = &self.sched.dialog else { return };
        let text = d.text.read(cx).text().trim().to_string();
        let typed = expr
            .map(str::to_string)
            .unwrap_or_else(|| d.time.read(cx).text().trim().to_string());
        let (target, editing) = (d.target.clone(), d.editing);
        let error = if text.is_empty() {
            Some("Escribe el mensaje que quieres enviar")
        } else if typed.is_empty() {
            Some("Indica cuándo: «14:30», «en 30 min» o «mañana 9:00»")
        } else {
            None
        };
        let at_ms = match (error, store::parse_when(&typed, self.sched_now())) {
            (None, Some(at)) => at,
            (None, None) => {
                self.set_dialog_error(
                    "Hora no válida: usa «14:30», «en 30 min» o «mañana 9:00»",
                    cx,
                );
                return;
            }
            (Some(e), _) => {
                self.set_dialog_error(e, cx);
                return;
            }
        };
        match editing {
            Some(id) => {
                {
                    let mut file = sched_global(cx).lock();
                    if let Some(s) = file.schedules_mut().iter_mut().find(|s| s.id == id) {
                        s.text = text;
                        s.at_ms = at_ms;
                        s.state = ScheduleState::Pending;
                    }
                    let _ = file.save();
                }
                self.schedules_changed(cx);
            }
            None => match target {
                Destination::Terminal { tab_id } => self.schedule_terminal(tab_id, text, at_ms, cx),
                Destination::Chat { thread_id } => {
                    self.schedule_chat(ThreadId(thread_id), text, at_ms, cx)
                }
            },
        }
        self.sched.dialog = None;
        self.focus_active(window, cx);
        self.refresh(cx);
    }

    fn set_dialog_error(&mut self, error: &'static str, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.sched.dialog {
            d.error = Some(error);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------------------
    // Render
    // -----------------------------------------------------------------------------------

    /// The "Programar mensaje" dialog.
    pub(super) fn schedule_overlay(
        &self,
        d: &ScheduleDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (backdrop, keys) = (cx.entity(), cx.entity());
        let target = self.destination_label(&d.target, cx);
        let title = if d.editing.is_some() {
            "Editar mensaje programado"
        } else {
            "Programar mensaje"
        };
        let quick = |expr: &'static str| {
            Button::tonal(SharedString::from(format!("sched-quick-{expr}")), &t, expr).on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.dialog_submit(Some(expr), window, cx)
                }),
            )
        };
        let field_box = |field: AnyElement| {
            div()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(Radius::MD))
                .bg(c.surface_3)
                .child(field)
        };
        let mut form = Card::new(&t)
            .tone(CardTone::High, &t)
            .radius(Radius::MD)
            .p_4()
            .w(px(440.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(ty.ui_size_lg))
                    .text_color(c.text)
                    .whitespace_nowrap()
                    .child(title),
            )
            .child(
                div()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(format!("Para {target}"))),
            )
            .child(field_box(d.text.clone().into_any_element()))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(quick("en 30 min"))
                    .child(quick("en 1 h"))
                    .child(quick("mañana 9:00")),
            )
            .child(field_box(d.time.clone().into_any_element()));
        if let Some(e) = d.error {
            form = form.child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.error)
                    .child(e),
            );
        }
        let form = form.child(
            div()
                .flex()
                .flex_row()
                .justify_end()
                .gap(px(8.0))
                .child(Button::ghost("sched-cancel", &t, "Cancelar").on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.dialog_close(window, cx)),
                ))
                .child(
                    Button::primary("sched-go", &t, "Programar").on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.dialog_submit(None, window, cx),
                    )),
                ),
        );
        overlay(
            "sched-dialog",
            t.colors.scrim,
            move |window, cx| backdrop.update(cx, |s, cx| s.dialog_close(window, cx)),
            move |e, window, cx| {
                if e.keystroke.key == "escape" {
                    keys.update(cx, |s, cx| s.dialog_close(window, cx));
                    cx.stop_propagation();
                }
            },
            form.into_any_element(),
        )
    }

    /// The "Mensajes programados" list.
    pub(super) fn schedule_list_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (backdrop, keys) = (cx.entity(), cx.entity());
        let mut list: Vec<Schedule> = sched_global(cx)
            .lock()
            .schedules()
            .iter()
            .filter(|s| s.state != ScheduleState::Sent)
            .cloned()
            .collect();
        // Pending first, soonest first; then the ones that need a decision.
        list.sort_by_key(|s| (s.state != ScheduleState::Pending, s.at_ms));
        let body: AnyElement = if list.is_empty() {
            div()
                .py(px(8.0))
                .text_size(px(ty.ui_size_md))
                .text_color(c.muted)
                .child("No hay mensajes programados.")
                .into_any_element()
        } else {
            let rows: Vec<AnyElement> = list.iter().map(|s| self.schedule_row(s, cx)).collect();
            div()
                .id("sched-rows")
                .max_h(px(360.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .children(rows)
                .into_any_element()
        };
        let card = Card::new(&t)
            .tone(CardTone::High, &t)
            .radius(Radius::MD)
            .p_4()
            .w(px(620.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(ty.ui_size_lg))
                    .text_color(c.text)
                    .whitespace_nowrap()
                    .child("Mensajes programados"),
            )
            .child(body)
            .child(div().flex().flex_row().justify_end().child(
                Button::ghost("sched-list-close", &t, "Cerrar").on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.close_schedule_list(window, cx),
                )),
            ));
        let focus = self.sched.list_focus.clone();
        overlay(
            "sched-list",
            t.colors.scrim,
            move |window, cx| backdrop.update(cx, |s, cx| s.close_schedule_list(window, cx)),
            move |e, window, cx| {
                if e.keystroke.key == "escape" {
                    keys.update(cx, |s, cx| s.close_schedule_list(window, cx));
                    cx.stop_propagation();
                }
            },
            div().track_focus(&focus).child(card).into_any_element(),
        )
    }

    fn schedule_row(&self, s: &Schedule, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let id = s.id;
        let missing = s.state == ScheduleState::Orphan
            || (s.state == ScheduleState::Pending && !self.destination_exists(&s.destination, cx));
        let label = self.destination_label(&s.destination, cx);
        let preview = store::first_words(&s.text, 8);
        let when = store::format_when(s.at_ms, self.sched_now());
        let status = if missing {
            "sin destino".to_string()
        } else if s.state == ScheduleState::Expired {
            format!("venció {when}")
        } else {
            when
        };
        let can_send = !missing && s.state != ScheduleState::Orphan;
        let can_edit = !missing;
        let cancel_label = if s.state == ScheduleState::Pending {
            "Cancelar"
        } else {
            "Descartar"
        };
        let btn = |key: &str, text: &'static str| {
            Button::ghost(SharedString::from(format!("sched-{key}-{id}")), &t, text)
        };
        div()
            .id(SharedString::from(format!("sched-row-{id}")))
            .debug_selector(move || format!("sched-row-{id}"))
            .w_full()
            .px(px(6.0))
            .py(px(4.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .rounded(px(Radius::CONTROL))
            .child(icon(
                Icon::History,
                16.0,
                if missing { c.warning } else { c.muted },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_md))
                            .text_color(c.text)
                            .child(SharedString::from(label)),
                    )
                    .child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(if missing { c.warning } else { c.muted })
                            .child(SharedString::from(format!("{status} · {preview}"))),
                    ),
            )
            .when(can_edit, |d| {
                d.child(btn("edit", "Editar").on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| this.edit_schedule(id, window, cx),
                )))
            })
            .when(can_send, |d| {
                d.child(btn("now", "Enviar ahora").on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.send_schedule_now(id, cx)),
                ))
            })
            .child(btn("cancel", cancel_label).on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.cancel_schedule(id, cx)),
            ))
            .into_any_element()
    }
}

/// A full-window scrim with `content` centred. A click on the scrim runs `on_backdrop`; `Esc`
/// (while focus is inside) runs `on_key`.
pub(super) fn overlay(
    id: &'static str,
    scrim: theme::Rgba,
    on_backdrop: impl Fn(&mut Window, &mut App) + 'static,
    on_key: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    content: AnyElement,
) -> AnyElement {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .bg(Hsla::from(scrim))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            on_backdrop(window, cx)
        })
        .on_key_down(on_key)
        .child(
            div()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(content),
        )
        .into_any_element()
}
