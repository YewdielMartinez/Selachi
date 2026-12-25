//! "¿Cuándo se envía?": the panel that picks the time of a scheduled message. One free-form line
//! ("en 30 min", "lunes 9:00"), a few shortcuts, the kit's calendar and its time field, all kept in
//! step, plus a sentence that says when the message leaves. The chat composer and the app's
//! "Programar mensaje" dialog share it; the owner has the button that schedules.
//!
//! Create it when the panel opens and drop it when it closes: "today" is read once.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, IntoElement, Render, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::{
    Button, Date, DateRange, RangeCalendar, RangeCalendarEvent, RangeSelection, SegmentFieldModel,
    SegmentKind, TextField, TextFieldEvent, TimeField, TimeFieldState, TimeValue,
};

/// Times one click away. Each one is an expression [`store::parse_when`] reads.
const SHORTCUTS: [&str; 5] = ["en 30 min", "en 1 h", "en 3 h", "mañana 9:00", "lunes 9:00"];
/// Seven days of the kit's calendar plus its padding.
const CALENDAR_W: f32 = 304.0;
const SIDE_W: f32 = 212.0;
const GAP: f32 = 12.0;
/// Width the panel needs to show both columns.
pub const WHEN_PICKER_W: f32 = CALENDAR_W + GAP + SIDE_W;

const NOT_UNDERSTOOD: &str =
    "Hora no válida: prueba «14:30», «en 30 min», «lunes 9:00» o «24/12 18:00»";
const NO_TIME: &str = "Completa la hora de envío";
const PAST: &str = "Esa hora ya pasó";

/// What the user did in the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhenEvent {
    /// `Enter` in the free-form line: schedule with what is chosen.
    Submit,
    /// `Esc` in the free-form line.
    Cancel,
}

pub struct WhenPicker {
    theme: Theme,
    /// The wall clock (unix ms); tests bring their own.
    now: fn() -> i64,
    /// The free-form line. While it has text it decides, read again on every use, so "en 30 min"
    /// counts from the moment of the click.
    expr: Entity<TextField>,
    calendar: Entity<RangeCalendar>,
    time: Rc<RefCell<TimeFieldState>>,
    /// The owner asked for a time that is not valid: say why.
    flagged: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<WhenEvent> for WhenPicker {}

impl WhenPicker {
    /// `at` is the time shown at first (unix ms); without one, an hour from now.
    pub fn new(theme: Theme, now: fn() -> i64, at: Option<i64>, cx: &mut Context<Self>) -> Self {
        const FIVE_MIN: i64 = 5 * 60_000;
        let start = at
            .filter(|at| *at > now())
            .unwrap_or_else(|| (now() + 60 * 60_000 + FIVE_MIN - 1) / FIVE_MIN * FIVE_MIN);
        let expr = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("en 30 min · lunes 9:00")
        });
        let today = split(now()).map(|(day, _)| day);
        let calendar = cx.new(|cx| {
            let mut c = RangeCalendar::new("when-calendar", theme, cx)
                .selection(RangeSelection::Single)
                .locale("es")
                .first_day(1)
                .min(today);
            if let Some(today) = today {
                c = c.with_today(today);
            }
            c.value(split(start).map(|(day, _)| one_day(day)))
        });
        let time = TimeFieldState::shared(SegmentFieldModel::new(
            SegmentKind::Time,
            "es",
            None,
            false,
        ));
        if let Some((_, at)) = split(start) {
            time.borrow_mut().set_time(at);
        }
        let subs = vec![
            cx.subscribe(&expr, |this, _, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed => this.on_expr(cx),
                TextFieldEvent::Submit => cx.emit(WhenEvent::Submit),
                TextFieldEvent::Cancel => cx.emit(WhenEvent::Cancel),
                _ => {}
            }),
            cx.subscribe(&calendar, |this, _, ev: &RangeCalendarEvent, cx| {
                if matches!(ev, RangeCalendarEvent::Changed(_)) {
                    this.on_fields(cx);
                }
            }),
        ];
        Self {
            theme,
            now,
            expr,
            calendar,
            time,
            flagged: false,
            _subs: subs,
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.expr.update(cx, |f, cx| f.set_theme(theme, cx));
        self.calendar.update(cx, |c, cx| c.set_theme(theme, cx));
        cx.notify();
    }

    /// Focus on the free-form line: typing is the quickest way.
    pub fn focus(&self, window: &mut Window, cx: &App) {
        self.expr.read(cx).focus(window);
    }

    /// Fills the free-form line, like a shortcut does.
    pub fn set_expr(&mut self, expr: &str, cx: &mut Context<Self>) {
        self.expr.update(cx, |f, cx| f.set_text(expr, cx));
        self.on_expr(cx);
    }

    /// When the message leaves (unix ms), or why it cannot be scheduled.
    pub fn at_ms(&self, cx: &App) -> Result<i64, &'static str> {
        let now = (self.now)();
        let expr = self.expr.read(cx).text().trim();
        if !expr.is_empty() {
            return store::parse_when(expr, now).ok_or(NOT_UNDERSTOOD);
        }
        let day = self.calendar.read(cx).value_range().map(|r| r.start);
        let (Some(day), Some(time)) = (day, self.time.borrow().time()) else {
            return Err(NO_TIME);
        };
        store::local_ms(
            day.year(),
            u32::from(day.month()),
            u32::from(day.day()),
            time.hour,
            time.minute,
        )
        .filter(|at| *at > now)
        .ok_or(PAST)
    }

    /// Like [`at_ms`](Self::at_ms) for the button that schedules: a time that is not valid is
    /// explained in the panel.
    pub fn confirm(&mut self, cx: &mut Context<Self>) -> Option<i64> {
        let at = self.at_ms(cx).ok();
        self.flagged = at.is_none();
        cx.notify();
        at
    }

    /// The error on screen (tests).
    pub fn error(&self, cx: &App) -> Option<&'static str> {
        self.flagged.then(|| self.at_ms(cx).err()).flatten()
    }

    /// The free-form line changed: the calendar and the time follow it.
    fn on_expr(&mut self, cx: &mut Context<Self>) {
        self.flagged = false;
        if let Some((day, time)) = self.at_ms(cx).ok().and_then(split) {
            if self.time.borrow().time() != Some(time) {
                self.time.borrow_mut().set_time(time);
            }
            self.calendar.update(cx, |c, cx| {
                if c.value_range() != Some(one_day(day)) {
                    c.set_value(Some(one_day(day)), true, cx);
                }
            });
        }
        cx.notify();
    }

    /// The day or the time was chosen by hand: they decide from now on.
    fn on_fields(&mut self, cx: &mut Context<Self>) {
        self.flagged = false;
        self.expr.update(cx, |f, cx| f.set_text("", cx));
        cx.notify();
    }

    fn summary(&self, cx: &App) -> AnyElement {
        let c = self.theme.colors;
        let (text, color) = match self.at_ms(cx) {
            Ok(at) => (
                format!("Se enviará {}", store::format_when_long(at, (self.now)())),
                c.text,
            ),
            Err(e) => (e.to_string(), if self.flagged { c.error } else { c.muted }),
        };
        div()
            .debug_selector(|| "when-summary".to_string())
            .w_full()
            .text_size(px(self.theme.typography.ui_size_sm))
            .text_color(color)
            .child(SharedString::from(text))
            .into_any_element()
    }
}

/// The local day and time of `ms`.
fn split(ms: i64) -> Option<(Date, TimeValue)> {
    let (year, month, day, hour, minute) = store::local_parts(ms)?;
    let date = Date::new(year, month as u8, day as u8)?;
    let time = TimeValue {
        hour,
        minute,
        second: 0,
    };
    Some((date, time))
}

fn one_day(day: Date) -> DateRange {
    DateRange {
        start: day,
        end: day,
    }
}

impl Render for WhenPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let c = t.colors;
        let this = cx.entity();
        let label = |text: &'static str| {
            div()
                .text_size(px(t.typography.ui_size_sm))
                .text_color(c.muted)
                .child(text)
        };
        let shortcuts = SHORTCUTS.into_iter().enumerate().map(|(i, expr)| {
            Button::tonal(SharedString::from(format!("when-quick-{i}")), &t, expr).on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.set_expr(expr, cx)),
            )
        });
        div()
            .w(px(WHEN_PICKER_W))
            .flex()
            .flex_row()
            .gap(px(GAP))
            .child(
                div()
                    .w(px(CALENDAR_W))
                    .flex_none()
                    .child(self.calendar.clone()),
            )
            .child(
                div()
                    .w(px(SIDE_W))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(Radius::MD))
                            .bg(c.surface_3)
                            .child(self.expr.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(shortcuts),
                    )
                    .child(label("Hora"))
                    .child(
                        TimeField::new("when-time", &t, self.time.clone())
                            .on_change(move |_, _, cx| this.update(cx, |p, cx| p.on_fields(cx))),
                    )
                    .child(self.summary(cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    /// Thursday 24 December 2026, 10:00 local.
    fn now() -> i64 {
        store::local_ms(2026, 12, 24, 10, 0).unwrap()
    }

    fn picker(
        cx: &mut TestAppContext,
        at: Option<i64>,
    ) -> (Entity<WhenPicker>, &mut VisualTestContext) {
        cx.update(crate::init);
        let (p, vcx) =
            cx.add_window_view(move |_, cx| WhenPicker::new(Theme::dark(), now, at, cx));
        vcx.run_until_parked();
        (p, vcx)
    }

    fn shown(p: &Entity<WhenPicker>, vcx: &mut VisualTestContext) -> (Date, TimeValue) {
        p.read_with(vcx, |p, cx| {
            let day = p.calendar.read(cx).value_range().unwrap().start;
            (day, p.time.borrow().time().unwrap())
        })
    }

    fn at(hour: u32, minute: u32) -> TimeValue {
        TimeValue {
            hour,
            minute,
            second: 0,
        }
    }

    #[gpui::test]
    fn it_opens_an_hour_ahead_or_on_the_given_time(cx: &mut TestAppContext) {
        let (p, vcx) = picker(cx, None);
        assert_eq!(shown(&p, vcx), (Date::from_ymd(2026, 12, 24), at(11, 0)));
        assert_eq!(
            p.read_with(vcx, |p, cx| p.at_ms(cx)),
            Ok(now() + 60 * 60_000)
        );
        let later = store::local_ms(2027, 1, 5, 8, 15).unwrap();
        let p = vcx.update(|_, cx| cx.new(|cx| WhenPicker::new(Theme::dark(), now, Some(later), cx)));
        assert_eq!(p.read_with(vcx, |p, cx| p.at_ms(cx)), Ok(later));
    }

    #[gpui::test]
    fn a_shortcut_moves_the_calendar_and_the_time(cx: &mut TestAppContext) {
        let (p, vcx) = picker(cx, None);
        ui_kit::testing::click_id(vcx, "when-quick-4");
        vcx.run_until_parked();
        assert_eq!(shown(&p, vcx), (Date::from_ymd(2026, 12, 28), at(9, 0)));
        assert_eq!(
            p.read_with(vcx, |p, cx| p.at_ms(cx)),
            Ok(store::local_ms(2026, 12, 28, 9, 0).unwrap())
        );
    }

    #[gpui::test]
    fn choosing_a_day_keeps_the_time_and_replaces_the_text(cx: &mut TestAppContext) {
        let (p, vcx) = picker(cx, None);
        p.update(vcx, |p, cx| {
            p.set_expr("mañana 18:30", cx);
            p.calendar.update(cx, |c, cx| {
                let day = one_day(Date::from_ymd(2026, 12, 30));
                c.set_value(Some(day), false, cx);
                cx.emit(RangeCalendarEvent::Changed(day));
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            p.read_with(vcx, |p, cx| (
                p.expr.read(cx).text().to_string(),
                p.at_ms(cx)
            )),
            (
                String::new(),
                Ok(store::local_ms(2026, 12, 30, 18, 30).unwrap())
            )
        );
    }

    #[gpui::test]
    fn a_time_that_cannot_be_used_is_explained(cx: &mut TestAppContext) {
        let (p, vcx) = picker(cx, None);
        p.update(vcx, |p, cx| {
            p.set_expr("cuando puedas", cx);
            assert_eq!(p.error(cx), None, "not while typing");
            assert_eq!(p.confirm(cx), None);
            assert_eq!(p.error(cx), Some(NOT_UNDERSTOOD));
            p.set_expr("", cx);
            p.time.borrow_mut().set_time(at(9, 0));
            assert_eq!(p.confirm(cx), None);
            assert_eq!(p.error(cx), Some(PAST));
            p.time.borrow_mut().clear();
            assert_eq!(p.at_ms(cx), Err(NO_TIME));
        });
    }
}
