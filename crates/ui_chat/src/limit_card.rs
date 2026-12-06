//! The card a usage limit leaves in the thread: what hit, when it resets, and the agents that can
//! take over. The model is pure (tested here); the element is [`ChatView::limit_card_el`].
//!
//! Also the chip above the composer that warns when a window is close to its limit (90 % or more).

use agents_driver::{AgentKind, RateWindow};
use chat_core::agent_label;
use chat_core::limit::{self, Alternative, LimitHit};
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, IntoElement, ParentElement, SharedString, Styled,
    div, px,
};
use ui_kit::{Button, Card, GhostButton, Icon, Spinner, icon};

use crate::chat_view::ChatView;

/// Used percent from which the composer shows the warning chip.
pub const NEAR_LIMIT_PERCENT: f64 = 90.0;

/// One agent the card offers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LimitOption {
    pub label: String,
    pub agent: AgentKind,
    pub model: Option<String>,
}

/// Where the card is in its story.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CardState {
    /// The host is looking for the agents that can take over.
    Searching,
    /// The alternatives, least used first (may be empty).
    Options(Vec<LimitOption>),
    /// The message was scheduled for the reset (unix ms).
    Scheduled { at_ms: i64 },
}

/// Everything the card shows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LimitCard {
    /// "Claude Code llegó a su límite semanal".
    pub headline: String,
    /// "se reinicia en 1 d 5 h" (absent when the source gave no reset).
    pub reset: Option<String>,
    pub state: CardState,
    /// "Esperar al reinicio" is offered: the reset is known and there is a message to resend.
    pub can_wait: bool,
}

/// "Claude Code llegó a su límite semanal".
pub fn headline(hit: &LimitHit) -> String {
    format!(
        "{} llegó a su límite {}",
        agent_label(&hit.agent),
        hit.window.phrase()
    )
}

/// "Continuar con Codex (12 % usado)", "Continuar con OpenCode · deepseek-flash".
pub fn option_label(alt: &Alternative) -> String {
    let mut out = format!("Continuar con {}", agent_label(&alt.agent));
    if let Some(m) = alt.model.as_deref().filter(|m| !m.trim().is_empty()) {
        out.push_str(&format!(" · {m}"));
    }
    if let Some(p) = alt.used_percent {
        out.push_str(&format!(" ({:.0} % usado)", p));
    }
    out
}

/// Builds the card of `hit` at `now_ms`. `options` is `None` while the host still searches.
pub fn card(
    hit: &LimitHit,
    now_ms: i64,
    options: Option<&[Alternative]>,
    scheduled_at: Option<i64>,
    can_wait: bool,
) -> LimitCard {
    let state = match (scheduled_at, options) {
        (Some(at_ms), _) => CardState::Scheduled { at_ms },
        (None, None) => CardState::Searching,
        (None, Some(alts)) => CardState::Options(
            alts.iter()
                .map(|a| LimitOption {
                    label: option_label(a),
                    agent: a.agent.clone(),
                    model: a.model.clone(),
                })
                .collect(),
        ),
    };
    LimitCard {
        headline: headline(hit),
        reset: hit
            .resets_at_ms
            .map(|r| format!("se reinicia en {}", limit::reset_in(now_ms, r))),
        state,
        can_wait: can_wait && hit.resets_at_ms.is_some(),
    }
}

/// The text of the composer chip when a window is at [`NEAR_LIMIT_PERCENT`] or more but not yet
/// at 100 % (at 100 % the card takes over). The window with the highest use wins.
pub fn near_limit(windows: &[RateWindow]) -> Option<String> {
    windows
        .iter()
        .filter(|w| w.used_percent >= NEAR_LIMIT_PERCENT && w.used_percent < 100.0)
        .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
        .map(|w| {
            let window = limit::window_of_name(&w.name, w.window_mins);
            format!("Límite {} al {:.0} %", window.phrase(), w.used_percent)
        })
}

impl ChatView {
    /// The element of a limit card. Its buttons call back into the view.
    pub(crate) fn limit_card_el(&self, card: &LimitCard, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut body = Card::new(&t)
            .w_full()
            .min_w_0()
            .my(px(8.0))
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child(icon(Icon::Alert, 16.0, t.colors.warning))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(SharedString::from(card.headline.clone())),
                    ),
            );
        if let Some(reset) = &card.reset {
            body = body.child(
                div()
                    .pl(px(24.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(reset.clone())),
            );
        }
        body = match &card.state {
            CardState::Searching => body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child(Spinner::new(c.accent))
                    .child("Buscando agentes con límite libre…"),
            ),
            CardState::Options(options) if options.is_empty() => body.child(
                div()
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child("Ningún otro agente está listo ahora mismo."),
            ),
            CardState::Options(options) => {
                let buttons: Vec<AnyElement> = options
                    .iter()
                    .enumerate()
                    .map(|(i, opt)| {
                        let label = opt.label.clone();
                        let id = format!("limit-alt-{i}");
                        let on = cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.choose_limit_option(i, cx)
                        });
                        if i == 0 {
                            Button::primary(id, &t, label)
                                .on_click(on)
                                .into_any_element()
                        } else {
                            Button::tonal(id, &t, label).on_click(on).into_any_element()
                        }
                    })
                    .collect();
                body.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .children(buttons),
                )
            }
            CardState::Scheduled { at_ms } => body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child(icon(Icon::History, 14.0, c.muted))
                    .child(SharedString::from(format!(
                        "Reenvío programado · {}",
                        store::format_when(*at_ms, store::now_ms())
                    ))),
            ),
        };
        if card.can_wait && !matches!(card.state, CardState::Scheduled { .. }) {
            body =
                body.child(
                    div().flex().flex_row().child(
                        GhostButton::new("limit-wait", &t, "Esperar al reinicio")
                            .icon(Icon::History)
                            .tooltip("Reenvía el último mensaje cuando se reinicie el límite")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.wait_for_limit_reset(cx)
                            })),
                    ),
                );
        }
        body.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agents_driver::AgentKind;
    use chat_core::limit::LimitWindow;

    const NOW: i64 = 1_796_400_000_000;

    fn hit(agent: AgentKind, window: LimitWindow, reset: Option<i64>) -> LimitHit {
        LimitHit {
            agent,
            window,
            resets_at_ms: reset,
            detected_ms: NOW,
        }
    }

    #[test]
    fn headline_names_agent_and_window() {
        let h = hit(AgentKind::ClaudeCode, LimitWindow::Weekly, None);
        assert_eq!(headline(&h), "Claude Code llegó a su límite semanal");
        let s = hit(AgentKind::Codex, LimitWindow::FiveHours, None);
        assert_eq!(headline(&s), "Codex llegó a su límite de 5 horas");
    }

    #[test]
    fn option_labels_show_model_and_usage_when_known() {
        let codex = Alternative {
            agent: AgentKind::Codex,
            model: None,
            used_percent: Some(12.4),
        };
        assert_eq!(option_label(&codex), "Continuar con Codex (12 % usado)");
        let open = Alternative {
            agent: AgentKind::OpenCode,
            model: Some("deepseek-flash".into()),
            used_percent: None,
        };
        assert_eq!(
            option_label(&open),
            "Continuar con OpenCode · deepseek-flash"
        );
        let blank_model = Alternative {
            model: Some("  ".into()),
            ..open
        };
        assert_eq!(option_label(&blank_model), "Continuar con OpenCode");
    }

    #[test]
    fn card_states_follow_the_host_answer() {
        let h = hit(
            AgentKind::ClaudeCode,
            LimitWindow::Weekly,
            Some(NOW + (24 + 5) * 3_600_000),
        );
        let searching = card(&h, NOW, None, None, true);
        assert_eq!(searching.state, CardState::Searching);
        assert_eq!(searching.reset.as_deref(), Some("se reinicia en 1 d 5 h"));
        assert!(searching.can_wait);

        let alts = vec![Alternative {
            agent: AgentKind::Codex,
            model: None,
            used_percent: Some(12.0),
        }];
        let ready = card(&h, NOW, Some(&alts), None, true);
        match &ready.state {
            CardState::Options(o) => assert_eq!(o[0].label, "Continuar con Codex (12 % usado)"),
            other => panic!("{other:?}"),
        }
        let scheduled = card(&h, NOW, Some(&alts), Some(NOW + 1000), true);
        assert_eq!(scheduled.state, CardState::Scheduled { at_ms: NOW + 1000 });
    }

    #[test]
    fn no_reset_means_no_wait_and_no_reset_line() {
        let h = hit(AgentKind::Codex, LimitWindow::Other, None);
        let c = card(&h, NOW, Some(&[]), None, true);
        assert!(c.reset.is_none());
        assert!(!c.can_wait, "without a reset there is nothing to wait for");
    }

    #[test]
    fn near_limit_chip_only_between_90_and_100() {
        let w = |name: &str, p: f64| RateWindow {
            name: name.into(),
            used_percent: p,
            window_mins: None,
            resets_at: None,
        };
        assert_eq!(near_limit(&[w("seven_day", 89.9)]), None);
        assert_eq!(
            near_limit(&[w("five_hour", 93.2), w("seven_day", 95.0)]).as_deref(),
            Some("Límite semanal al 95 %")
        );
        assert_eq!(
            near_limit(&[w("seven_day", 100.0)]),
            None,
            "the card takes over at 100 %"
        );
        assert_eq!(near_limit(&[]), None);
    }
}
