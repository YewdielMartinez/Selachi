//! The context meter of the chat header, and the one-time "Compactar" suggestion.
//!
//! The numbers come from `chat_core`'s [`ContextUsage`] (used / window tokens of the last turn,
//! see `state/apply.rs`). The meter is hidden while the window is unknown; it turns amber above
//! 70 % and red above 85 %. Past 80 % the view offers to compact once, using the thread's existing
//! `compact()`.

use gpui::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString, Styled as _, div, prelude::*,
    px, relative,
};
use chat_core::ContextUsage;
use theme::{Radius, Theme};
use ui_kit::{Button, Icon, Tooltip, icon};

use crate::chat_view::ChatView;
use crate::util::{format_tokens, format_window};

/// Above this share the bar/percent turns amber.
pub const WARN_PCT: f32 = 70.0;
/// Above this share they turn red.
pub const DANGER_PCT: f32 = 85.0;
/// Above this share the view suggests compacting (once).
pub const SUGGEST_PCT: f32 = 80.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Normal,
    Warn,
    Danger,
}

/// The tone of a meter at `percent` (0..=100).
pub fn level(percent: f32) -> Level {
    if percent > DANGER_PCT {
        Level::Danger
    } else if percent > WARN_PCT {
        Level::Warn
    } else {
        Level::Normal
    }
}

pub fn color(level: Level, theme: &Theme) -> gpui::Rgba {
    match level {
        Level::Normal => theme.colors.accent,
        Level::Warn => theme.colors.warning,
        Level::Danger => theme.colors.error,
    }
}

/// Whether there is a known window to measure against.
pub fn visible(usage: Option<ContextUsage>) -> bool {
    usage.is_some_and(|u| u.window_tokens > 0)
}

/// Whether the "Compactar" suggestion should appear now (and only now: `shown` is set once).
pub fn should_suggest(percent: f32, shown: bool) -> bool {
    !shown && percent > SUGGEST_PCT
}

/// Tooltip text with the exact numbers.
pub fn tooltip(usage: &ContextUsage) -> String {
    format!(
        "Contexto: {} de {} tokens ({} %)",
        format_tokens(usage.used_tokens),
        format_window(usage.window_tokens),
        usage.percent.round() as i64
    )
}

impl ChatView {
    /// The compact bar + percentage in the header, or `None` while the window is unknown.
    pub(crate) fn context_meter(&self) -> Option<AnyElement> {
        let usage = self.context_usage()?;
        if !visible(Some(usage)) {
            return None;
        }
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let lvl = level(usage.percent);
        let tone = color(lvl, &t);
        let ratio = (usage.percent / 100.0).clamp(0.0, 1.0);
        let text_color = if lvl == Level::Normal { c.muted } else { tone };
        Some(
            div()
                .id("chat-context")
                .debug_selector(|| "chat-context".to_string())
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .tooltip(Tooltip::text(&t, tooltip(&usage)))
                .child(
                    div()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(text_color)
                        .child(SharedString::from(format!(
                            "{}%",
                            usage.percent.round() as i64
                        ))),
                )
                .child(
                    div()
                        .w(px(44.0))
                        .h(px(4.0))
                        .rounded(px(Radius::PILL))
                        .bg(c.surface_3)
                        .overflow_hidden()
                        .child(div().h_full().w(relative(ratio)).bg(tone)),
                )
                .into_any_element(),
        )
    }

    /// The one-time inline suggestion, once the context passes [`SUGGEST_PCT`].
    pub(crate) fn compact_suggestion(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let usage = self.context_usage()?;
        if !visible(Some(usage)) || !should_suggest(usage.percent, self.compact_suggested) {
            return None;
        }
        self.compact_suggested = true;
        let t = self.theme;
        let c = t.colors;
        Some(
            div()
                .id("compact-suggest")
                .debug_selector(|| "compact-suggest".to_string())
                .w_full()
                .mb(px(6.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(Radius::XS))
                .bg(c.surface_1)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(12.5))
                .text_color(c.text)
                .child(icon(Icon::Alert, 16.0, c.warning))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child("El contexto está casi lleno"),
                )
                .child(
                    Button::ghost("compact-now", &t, "Compactar")
                        .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                            this.compact_now(cx)
                        })),
                )
                .child(
                    div()
                        .id("compact-dismiss")
                        .size(px(20.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(Radius::CHIP))
                        .cursor_pointer()
                        .hover(move |s| s.bg(c.surface_3))
                        .child(icon(Icon::Close, 10.0, c.muted))
                        .on_click(cx.listener(|_, _: &gpui::ClickEvent, _, cx| cx.notify())),
                )
                .into_any_element(),
        )
    }

    fn compact_now(&mut self, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime() else { return };
        if let Err(e) = rt.compact() {
            self.hub
                .update(cx, |h, cx| h.report_error("no se pudo compactar", e, cx));
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(used: u64, window: u64) -> Option<ContextUsage> {
        Some(ContextUsage {
            used_tokens: used,
            window_tokens: window,
            percent: if window == 0 {
                0.0
            } else {
                used as f32 / window as f32 * 100.0
            },
        })
    }

    #[test]
    fn thresholds_are_seventy_and_eighty_five() {
        assert_eq!(level(0.0), Level::Normal);
        assert_eq!(level(70.0), Level::Normal);
        assert_eq!(level(70.1), Level::Warn);
        assert_eq!(level(85.0), Level::Warn);
        assert_eq!(level(85.1), Level::Danger);
    }

    #[test]
    fn meter_hidden_without_a_window() {
        assert!(!visible(None));
        assert!(!visible(usage(10, 0)));
        assert!(visible(usage(10, 1000)));
    }

    #[test]
    fn suggestion_fires_once_past_eighty() {
        assert!(!should_suggest(80.0, false));
        assert!(should_suggest(80.1, false));
        assert!(!should_suggest(80.1, true));
        assert!(!should_suggest(10.0, false));
    }
}
