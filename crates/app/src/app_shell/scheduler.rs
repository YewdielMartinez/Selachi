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
//! * Files go with the message: a chat gets them as attachments, a terminal as quoted paths after the
//!   text. When one is gone at the time of sending, the message waits for the user instead of
//!   leaving incomplete.
//! * A destination that disappeared (thread deleted, tab closed) leaves the schedule as "sin
//!   destino" in the list: it is never lost silently.

use std::path::PathBuf;
use std::time::Duration;

use chat_core::ThreadId;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, ExternalPaths, FocusHandle, Focusable, Hsla, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, PathPromptOptions, SharedString, Subscription, Task,
    Window, div, prelude::*, px,
};
use panel_api::TabModel;
use store::{Destination, Schedule, ScheduleState};
use theme::Radius;
use ui_chat::{WHEN_PICKER_W, WhenEvent, WhenPicker};
use ui_kit::{
    Button, Card, CardTone, Chip, Icon, TextArea, TextFieldEvent, icon, text_field::act as text_act,
};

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
    pub(super) files: Vec<PathBuf>,
    pub(super) when: Entity<WhenPicker>,
    /// A line under the form (message empty). The panel of the time shows its own.
    pub(super) error: Option<&'static str>,
    _subs: Vec<Subscription>,
}

/// What a delivery attempt came to.
enum Delivery {
    Sent,
    /// The destination no longer exists.
    NoDestination,
    /// Files of the message are gone: the user decides.
    MissingFiles(String),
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
            self.deliver(&schedule, false, cx);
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
        attachments: Vec<PathBuf>,
        at_ms: i64,
        cx: &mut Context<Self>,
    ) {
        {
            let mut file = sched_global(cx).lock();
            let id = file.next_id();
            let _ = file.push(
                Schedule::new(id, destination, text, at_ms, self.sched_now())
                    .with_attachments(attachments),
            );
        }
        self.schedules_changed(cx);
    }

    /// A message scheduled from a chat composer ([`ui_chat::ChatEvent::Schedule`]) or the dialog.
    pub(super) fn schedule_message(
        &mut self,
        destination: Destination,
        text: String,
        attachments: Vec<PathBuf>,
        at_ms: i64,
        cx: &mut Context<Self>,
    ) {
        self.push_schedule(destination, text, attachments, at_ms, cx);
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

    /// Delivers one schedule to its destination and records the outcome. When some of its files are
    /// gone it is left for the user, unless `without_missing` (they chose to send it anyway).
    fn deliver(&mut self, schedule: &Schedule, without_missing: bool, cx: &mut Context<Self>) {
        let missing = schedule.missing_attachments();
        let files: Vec<PathBuf> = schedule
            .attachments
            .iter()
            .filter(|p| !missing.contains(&p.as_path()))
            .cloned()
            .collect();
        let nothing_left = schedule.text.trim().is_empty() && files.is_empty();
        let outcome = if !missing.is_empty() && (nothing_left || !without_missing) {
            Delivery::MissingFiles(missing_label(schedule))
        } else {
            let sent = match &schedule.destination {
                Destination::Terminal { tab_id } => {
                    self.type_in_terminal(*tab_id, &schedule.text, &files, cx)
                }
                Destination::Chat { thread_id } => {
                    self.send_to_thread(*thread_id, &schedule.text, files, cx)
                }
            };
            if sent {
                Delivery::Sent
            } else {
                Delivery::NoDestination
            }
        };
        let state = match outcome {
            Delivery::Sent => ScheduleState::Sent,
            Delivery::NoDestination => ScheduleState::Orphan,
            Delivery::MissingFiles(_) => ScheduleState::Expired,
        };
        self.set_schedule_state(schedule.id, state, cx);
        let label = self.destination_label(&schedule.destination, cx);
        self.show_hint(
            match outcome {
                Delivery::Sent => Hint::text(format!("Mensaje programado enviado a {label}")),
                Delivery::NoDestination => Hint::text(format!(
                    "No se envió el mensaje programado: {label} ya no existe"
                )),
                Delivery::MissingFiles(what) => {
                    Hint::text(format!("No se envió el mensaje programado: {what}"))
                        .with_action("Revisar", HintAction::OpenSchedules)
                }
            },
            cx,
        );
        self.schedules_changed(cx);
    }

    /// Types `text`, then the paths of `files`, and runs it.
    fn type_in_terminal(
        &self,
        tab_id: u64,
        text: &str,
        files: &[PathBuf],
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.terminal_tab(tab_id) else {
            return false;
        };
        tab.update(cx, |t, cx| {
            let mut line = text.to_string();
            if !files.is_empty() {
                line.push(' ');
                line.push_str(&t.quote_paths(files, cx));
            }
            t.input_as(&line, true, term_core::CommandOrigin::Agent, cx)
        });
        true
    }

    fn send_to_thread(&self, thread_id: i64, text: &str, files: Vec<PathBuf>, cx: &App) -> bool {
        let Some(hub) = self.chat.read(cx).hub() else {
            return false;
        };
        let store = hub.read(cx).store().clone();
        match store.open(ThreadId(thread_id)) {
            Ok(rt) => rt.send(text, files).is_ok(),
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
            self.deliver(&schedule, true, cx);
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

    /// "Editar": the dialog with the message, files and time of `id`.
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
        let (now, at) = (self.sched.now, editing.as_ref().map(|s| s.at_ms));
        let when = cx.new(|cx| WhenPicker::new(theme, now, at, cx));
        if let Some(s) = &editing {
            text.update(cx, |t, cx| t.set_text(&s.text, cx));
        }
        let focus = text.read(cx).focus_handle(cx);
        let subs = vec![
            cx.subscribe_in(&text, window, |this, _, ev: &TextFieldEvent, window, cx| {
                match ev {
                    TextFieldEvent::Submit => this.dialog_submit(window, cx),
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
            }),
            cx.subscribe_in(&when, window, |this, _, ev: &WhenEvent, window, cx| match ev {
                WhenEvent::Submit => this.dialog_submit(window, cx),
                WhenEvent::Cancel => this.dialog_close(window, cx),
            }),
        ];
        self.sched.dialog = Some(ScheduleDialog {
            target,
            editing: editing.as_ref().map(|s| s.id),
            text,
            files: editing.map(|s| s.attachments).unwrap_or_default(),
            when,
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

    /// Adds files to the dialog's message.
    pub(super) fn dialog_attach(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(d) = &mut self.sched.dialog else {
            return;
        };
        for p in paths {
            if !d.files.contains(&p) {
                d.files.push(p);
            }
        }
        d.error = None;
        cx.notify();
    }

    fn dialog_pick_files(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |s, cx| s.dialog_attach(paths, cx));
            }
        })
        .detach();
    }

    /// Schedules (or re-schedules) the dialog's message.
    pub(super) fn dialog_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &self.sched.dialog else { return };
        let text = d.text.read(cx).text().trim().to_string();
        let files = d.files.clone();
        let (target, editing, when) = (d.target.clone(), d.editing, d.when.clone());
        // A terminal runs what it gets: paths alone would be a command.
        let to_terminal = matches!(target, Destination::Terminal { .. });
        if text.is_empty() && (files.is_empty() || to_terminal) {
            self.set_dialog_error("Escribe el mensaje que quieres enviar", cx);
            return;
        }
        if let Some(d) = &mut self.sched.dialog {
            d.error = None;
        }
        let Some(at_ms) = when.update(cx, |w, cx| w.confirm(cx)) else {
            cx.notify();
            return;
        };
        match editing {
            Some(id) => {
                {
                    let mut file = sched_global(cx).lock();
                    if let Some(s) = file.schedules_mut().iter_mut().find(|s| s.id == id) {
                        s.text = text;
                        s.attachments = files;
                        s.at_ms = at_ms;
                        s.state = ScheduleState::Pending;
                    }
                    let _ = file.save();
                }
                self.schedules_changed(cx);
            }
            None => self.schedule_message(target, text, files, at_ms, cx),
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
            // Like the kit's popover: the time field is drawn for this surface.
            .bg(c.surface_1)
            .p_4()
            // The panel of the time plus the card's own padding.
            .w(px(WHEN_PICKER_W + 32.0))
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
            .child(
                field_box(d.text.clone().into_any_element()).capture_action(cx.listener(
                    |this, _: &text_act::Paste, _, cx| {
                        let files = ui_chat::clipboard_files(cx);
                        if !files.is_empty() {
                            this.dialog_attach(files, cx);
                            cx.stop_propagation();
                        }
                    },
                )),
            )
            .child(self.dialog_files(d, cx))
            .child(d.when.clone());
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
                        |this, _: &ClickEvent, window, cx| this.dialog_submit(window, cx),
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
            div()
                .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                    this.dialog_attach(paths.paths().to_vec(), cx);
                }))
                .child(form)
                .into_any_element(),
        )
    }

    /// "Adjuntar" and the files of the dialog's message.
    fn dialog_files(&self, d: &ScheduleDialog, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let chips = d.files.iter().enumerate().map(|(i, path)| {
            let path = path.clone();
            Chip::input(
                SharedString::from(format!("sched-file-{i}")),
                &t,
                file_label(&path),
            )
            .tooltip(path.display().to_string())
            .on_remove(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let Some(d) = &mut this.sched.dialog {
                    d.files.retain(|p| p != &path);
                }
                cx.notify();
            }))
        });
        div()
            .id("sched-files")
            .max_h(px(96.0))
            .overflow_y_scroll()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                Button::tonal("sched-attach", &t, "Adjuntar archivos").on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.dialog_pick_files(cx)),
                ),
            )
            .children(chips)
            .into_any_element()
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
        let files = match s.attachments.len() {
            0 => None,
            1 => Some("1 adjunto".to_string()),
            n => Some(format!("{n} adjuntos")),
        };
        let words = store::first_words(&s.text, 8);
        let lost = (!s.missing_attachments().is_empty()).then(|| missing_label(s));
        let preview = [Some(words).filter(|w| !w.is_empty()), files, lost]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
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

fn file_label(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// `falta informe.pdf`, `faltan 2 archivos`.
fn missing_label(s: &Schedule) -> String {
    match s.missing_attachments().as_slice() {
        [one] => format!("falta {}", file_label(one)),
        many => format!("faltan {} archivos", many.len()),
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
