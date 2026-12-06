//! Usage limits that end a turn: detection, the window they belong to and when they reset, and the
//! ranking of the other agents a thread can continue with.
//!
//! Pure: no I/O. The host reads the live limits (`agents_svc::live_limits`) and the installed
//! agents (`agents_driver::detect`) and hands them over as [`Candidate`]s.
//!
//! Three sources of a hit:
//! * the text of a failed turn (`Claude AI usage limit reached|1765000000`, Codex "hit your usage
//!   limit", an HTTP 429 from opencode): [`detect_error`];
//! * the windows the CLI pushed (`RateLimits`): a window at 100 %: [`detect_rate_windows`];
//! * the live reading of the provider (`ProviderLimits`): a window at 100 % or `rate-limited`:
//!   [`detect_live`].

use agents_driver::{AgentKind, RateWindow};
use agents_svc::live_limits::{LimitProvider, ProviderLimits};

/// The window a limit belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitWindow {
    /// The 5 hour session window.
    FiveHours,
    /// The 7 day window.
    Weekly,
    /// The 30 day window.
    Monthly,
    /// Not said.
    Other,
}

impl LimitWindow {
    /// What follows "llegó a su límite" in the card, in Spanish.
    pub fn phrase(self) -> &'static str {
        match self {
            LimitWindow::FiveHours => "de 5 horas",
            LimitWindow::Weekly => "semanal",
            LimitWindow::Monthly => "mensual",
            LimitWindow::Other => "de uso",
        }
    }
}

/// A limit that ended (or is about to end) a turn of a thread.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitHit {
    pub agent: AgentKind,
    pub window: LimitWindow,
    /// Unix milliseconds when the window resets, when the source says.
    pub resets_at_ms: Option<i64>,
    /// When the hit was noticed (unix ms). The host keys its lookups by it.
    pub detected_ms: i64,
}

/// Phrases (lowercase) that mean "the usage limit is reached" in the text of an error.
const LIMIT_PHRASES: [&str; 12] = [
    "usage limit",
    "rate limit",
    "rate-limited",
    "rate_limit",
    "limit reached",
    "limit_reached",
    "hit your limit",
    "too many requests",
    "http 429",
    "status 429",
    "error 429",
    "límite de uso",
];

/// A failed turn whose text says the usage limit is reached. `None` for any other error.
pub fn detect_error(agent: &AgentKind, text: &str, now_ms: i64) -> Option<LimitHit> {
    let lower = text.to_lowercase();
    if !LIMIT_PHRASES.iter().any(|p| lower.contains(p)) {
        return None;
    }
    Some(LimitHit {
        agent: agent.clone(),
        window: window_in_text(&lower),
        resets_at_ms: reset_in_text(text),
        detected_ms: now_ms,
    })
}

/// The first window the CLI reports at 100 % or more.
pub fn detect_rate_windows(
    agent: &AgentKind,
    windows: &[RateWindow],
    now_ms: i64,
) -> Option<LimitHit> {
    windows
        .iter()
        .find(|w| w.used_percent >= 100.0)
        .map(|w| LimitHit {
            agent: agent.clone(),
            window: window_of_name(&w.name, w.window_mins),
            resets_at_ms: w.resets_at.map(|s| s.saturating_mul(1000)),
            detected_ms: now_ms,
        })
}

/// A live reading with a window at 100 % or marked `rate-limited`.
pub fn detect_live(limits: &ProviderLimits, now_ms: i64) -> Option<LimitHit> {
    limits
        .windows
        .iter()
        .find(|w| w.rate_limited || w.used_percent >= 100.0)
        .map(|w| LimitHit {
            agent: kind_of(limits.provider),
            window: window_of_key(&w.key),
            resets_at_ms: w.resets_at_ms,
            detected_ms: now_ms,
        })
}

/// The agent kind of a live-limits provider.
pub fn kind_of(provider: LimitProvider) -> AgentKind {
    match provider {
        LimitProvider::OpenCodeGo => AgentKind::OpenCode,
        LimitProvider::Claude => AgentKind::ClaudeCode,
        LimitProvider::Codex => AgentKind::Codex,
    }
}

/// The highest used percent over the windows of a live reading.
pub fn max_used_percent(limits: &ProviderLimits) -> Option<f64> {
    limits
        .windows
        .iter()
        .map(|w| w.used_percent)
        .filter(|p| p.is_finite())
        .reduce(f64::max)
}

/// Window of a CLI rate window: by its length when it has one, else by its name.
pub fn window_of_name(name: &str, window_mins: Option<u64>) -> LimitWindow {
    match window_mins {
        Some(m) => window_of_minutes(m),
        None => match name {
            "five_hour" | "primary" => LimitWindow::FiveHours,
            "monthly" => LimitWindow::Monthly,
            n if n.starts_with("seven_day") || n == "secondary" || n == "weekly" => {
                LimitWindow::Weekly
            }
            _ => LimitWindow::Other,
        },
    }
}

/// Window of a live-reading key (`five_hour`, `seven_day_sonnet`, `monthly`, or `<N>m` for Codex).
pub fn window_of_key(key: &str) -> LimitWindow {
    match key {
        "five_hour" | "rolling" => LimitWindow::FiveHours,
        "monthly" => LimitWindow::Monthly,
        k if k.starts_with("seven_day") || k == "weekly" => LimitWindow::Weekly,
        k => match k.strip_suffix('m').and_then(|n| n.parse::<u64>().ok()) {
            Some(m) => window_of_minutes(m),
            None => LimitWindow::Other,
        },
    }
}

fn window_of_minutes(m: u64) -> LimitWindow {
    match m {
        0 => LimitWindow::Other,
        m if m <= 6 * 60 => LimitWindow::FiveHours,
        m if m >= 40_000 => LimitWindow::Monthly,
        m if m >= 10_000 => LimitWindow::Weekly,
        _ => LimitWindow::Other,
    }
}

/// The window named in an error text (already lowercase).
fn window_in_text(lower: &str) -> LimitWindow {
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if has(&["weekly", "week", "seven_day", "7 day", "semanal"]) {
        LimitWindow::Weekly
    } else if has(&["monthly", "month", "mensual", "30 day"]) {
        LimitWindow::Monthly
    } else if has(&[
        "five_hour",
        "5-hour",
        "5 hour",
        "five hour",
        "session",
        "sesión",
        "sesion",
    ]) {
        LimitWindow::FiveHours
    } else {
        LimitWindow::Other
    }
}

/// Claude writes the reset as `…reached|<unix seconds>`. Any other text gives `None`.
fn reset_in_text(text: &str) -> Option<i64> {
    text.split('|').skip(1).find_map(|piece| {
        let digits: String = piece
            .trim()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        // Ten digits is a unix time in seconds from 2001 to 2286; shorter numbers are not resets.
        (digits.len() >= 9)
            .then(|| digits.parse::<i64>().ok())
            .flatten()
            .map(|s| s.saturating_mul(1000))
    })
}

/// How long until the reset, in Spanish, without the "en": `1 d 5 h`, `42 min`, `menos de 1 min`.
pub fn reset_in(now_ms: i64, resets_at_ms: i64) -> String {
    let mins = (resets_at_ms.saturating_sub(now_ms).max(0)) / 60_000;
    if mins == 0 {
        return "menos de 1 min".to_string();
    }
    if mins < 60 {
        return format!("{mins} min");
    }
    let hours = mins / 60;
    if hours < 24 {
        let rem = mins % 60;
        return if rem == 0 {
            format!("{hours} h")
        } else {
            format!("{hours} h {rem} min")
        };
    }
    let days = hours / 24;
    let rem = hours % 24;
    if rem == 0 {
        format!("{days} d")
    } else {
        format!("{days} d {rem} h")
    }
}

/// One agent the thread could continue with, as the host found it.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub agent: AgentKind,
    /// The model the switch would use (`None`: the agent's own default).
    pub model: Option<String>,
    /// Installed, and its credentials gave a fresh reading.
    pub ready: bool,
    /// Highest used percent over its windows, when known.
    pub used_percent: Option<f64>,
    /// Its limit is hit right now.
    pub limited: bool,
}

/// An agent the card offers as "Continuar con …".
#[derive(Debug, Clone, PartialEq)]
pub struct Alternative {
    pub agent: AgentKind,
    pub model: Option<String>,
    pub used_percent: Option<f64>,
}

/// The candidates that can take over, the least used first. Excludes the agent that hit its
/// limit, the ones not ready and the ones at their limit. Unknown usage goes last; ties keep the
/// order given.
pub fn rank_alternatives(from: &AgentKind, candidates: &[Candidate]) -> Vec<Alternative> {
    let mut ok: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| c.ready && !c.limited && &c.agent != from)
        .collect();
    ok.sort_by(|a, b| match (a.used_percent, b.used_percent) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    ok.into_iter()
        .map(|c| Alternative {
            agent: c.agent.clone(),
            model: c.model.clone(),
            used_percent: c.used_percent,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agents_svc::live_limits::LiveWindow;

    const NOW: i64 = 1_796_400_000_000;

    fn cand(agent: AgentKind, ready: bool, used: Option<f64>, limited: bool) -> Candidate {
        Candidate {
            agent,
            model: None,
            ready,
            used_percent: used,
            limited,
        }
    }

    #[test]
    fn claude_turn_error_gives_window_and_reset_from_the_pipe() {
        // Real Claude Code text: the reset is a unix time in seconds after the pipe.
        let hit = detect_error(
            &AgentKind::ClaudeCode,
            "Claude AI usage limit reached|1796500000",
            NOW,
        )
        .expect("a limit");
        assert_eq!(hit.agent, AgentKind::ClaudeCode);
        assert_eq!(hit.window, LimitWindow::Other);
        assert_eq!(hit.resets_at_ms, Some(1_796_500_000_000));
        assert_eq!(hit.detected_ms, NOW);
    }

    #[test]
    fn codex_limit_text_names_the_window_and_has_no_machine_reset() {
        let text =
            "You've hit your usage limit for the weekly plan. Try again at Dec 9th, 2026 10:00 AM.";
        let hit = detect_error(&AgentKind::Codex, text, NOW).expect("a limit");
        assert_eq!(hit.window, LimitWindow::Weekly);
        assert_eq!(hit.resets_at_ms, None);
        let session = detect_error(
            &AgentKind::Codex,
            "You've hit your usage limit. five hour window",
            NOW,
        )
        .expect("a limit");
        assert_eq!(session.window, LimitWindow::FiveHours);
    }

    #[test]
    fn opencode_http_429_and_rate_limited_are_limits() {
        let hit = detect_error(&AgentKind::OpenCode, "HTTP 429 Too Many Requests", NOW);
        assert_eq!(hit.map(|h| h.window), Some(LimitWindow::Other));
        assert!(detect_error(&AgentKind::OpenCode, "status rate-limited", NOW).is_some());
    }

    #[test]
    fn spanish_limit_text_is_a_limit_and_other_errors_are_not() {
        let hit = detect_error(
            &AgentKind::OpenCode,
            "Alcanzaste el límite de uso mensual",
            NOW,
        )
        .expect("a limit");
        assert_eq!(hit.window, LimitWindow::Monthly);
        assert!(detect_error(&AgentKind::Codex, "connection reset by peer", NOW).is_none());
        assert!(detect_error(&AgentKind::Codex, "invalid api key", NOW).is_none());
        // A pipe with a short number is not a reset.
        let short = detect_error(&AgentKind::ClaudeCode, "usage limit reached|12", NOW).unwrap();
        assert_eq!(short.resets_at_ms, None);
    }

    #[test]
    fn rate_windows_at_100_percent_name_their_window() {
        let windows = vec![
            RateWindow {
                name: "five_hour".into(),
                used_percent: 42.0,
                window_mins: Some(300),
                resets_at: Some(1_796_400_000),
            },
            RateWindow {
                name: "seven_day".into(),
                used_percent: 100.0,
                window_mins: Some(10_080),
                resets_at: Some(1_796_900_000),
            },
        ];
        let hit = detect_rate_windows(&AgentKind::ClaudeCode, &windows, NOW).expect("hit");
        assert_eq!(hit.window, LimitWindow::Weekly);
        assert_eq!(hit.resets_at_ms, Some(1_796_900_000_000));
        let below = vec![RateWindow {
            used_percent: 99.9,
            ..windows[0].clone()
        }];
        assert!(detect_rate_windows(&AgentKind::ClaudeCode, &below, NOW).is_none());
    }

    #[test]
    fn codex_windows_without_minutes_fall_back_to_the_name() {
        let w = RateWindow {
            name: "primary".into(),
            used_percent: 100.0,
            window_mins: None,
            resets_at: None,
        };
        assert_eq!(
            window_of_name(&w.name, w.window_mins),
            LimitWindow::FiveHours
        );
        assert_eq!(window_of_name("secondary", None), LimitWindow::Weekly);
        assert_eq!(window_of_name("monthly", None), LimitWindow::Monthly);
        assert_eq!(window_of_name("mystery", None), LimitWindow::Other);
    }

    fn live(provider: LimitProvider, windows: Vec<(&str, f64, bool)>) -> ProviderLimits {
        ProviderLimits {
            provider,
            plan: None,
            windows: windows
                .into_iter()
                .map(|(k, p, rl)| LiveWindow {
                    key: k.into(),
                    used_percent: p,
                    resets_at_ms: Some(1_796_500_000_000),
                    rate_limited: rl,
                })
                .collect(),
            fetched_at_ms: NOW,
        }
    }

    #[test]
    fn live_readings_detect_100_percent_and_rate_limited() {
        let weekly_full = live(
            LimitProvider::Claude,
            vec![("five_hour", 20.0, false), ("seven_day", 100.0, false)],
        );
        let hit = detect_live(&weekly_full, NOW).expect("hit");
        assert_eq!(hit.agent, AgentKind::ClaudeCode);
        assert_eq!(hit.window, LimitWindow::Weekly);

        let opencode = live(
            LimitProvider::OpenCodeGo,
            vec![("five_hour", 14.0, false), ("seven_day", 91.0, true)],
        );
        let hit = detect_live(&opencode, NOW).expect("rate-limited window");
        assert_eq!(hit.agent, AgentKind::OpenCode);
        assert_eq!(hit.window, LimitWindow::Weekly);

        let codex_month = live(LimitProvider::Codex, vec![("43200m", 100.0, false)]);
        assert_eq!(
            detect_live(&codex_month, NOW).map(|h| h.window),
            Some(LimitWindow::Monthly)
        );
        let fine = live(LimitProvider::Codex, vec![("five_hour", 12.0, false)]);
        assert!(detect_live(&fine, NOW).is_none());
        assert_eq!(max_used_percent(&weekly_full), Some(100.0));
        assert_eq!(max_used_percent(&live(LimitProvider::Codex, vec![])), None);
    }

    #[test]
    fn reset_text_is_short_spanish() {
        assert_eq!(reset_in(NOW, NOW + 30_000), "menos de 1 min");
        assert_eq!(reset_in(NOW, NOW + 42 * 60_000), "42 min");
        assert_eq!(reset_in(NOW, NOW + (5 * 60 + 30) * 60_000), "5 h 30 min");
        assert_eq!(reset_in(NOW, NOW + (24 + 5) * 3_600_000), "1 d 5 h");
        assert_eq!(reset_in(NOW, NOW + 2 * 24 * 3_600_000), "2 d");
        assert_eq!(reset_in(NOW, NOW - 5_000), "menos de 1 min");
    }

    #[test]
    fn alternatives_are_ready_free_and_least_used_first() {
        let from = AgentKind::ClaudeCode;
        let candidates = vec![
            cand(AgentKind::ClaudeCode, true, Some(10.0), false),
            cand(AgentKind::Codex, true, Some(12.0), false),
            cand(AgentKind::OpenCode, true, None, false),
            cand(
                AgentKind::Acp {
                    command: "gemini".into(),
                },
                true,
                Some(1.0),
                false,
            ),
        ];
        let alts = rank_alternatives(&from, &candidates);
        let kinds: Vec<AgentKind> = alts.iter().map(|a| a.agent.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                AgentKind::Acp {
                    command: "gemini".into()
                },
                AgentKind::Codex,
                AgentKind::OpenCode
            ]
        );
        assert_eq!(alts[0].used_percent, Some(1.0));
        assert_eq!(alts[2].used_percent, None, "unknown usage goes last");
    }

    #[test]
    fn alternatives_skip_limited_unready_and_the_same_agent() {
        let from = AgentKind::Codex;
        let candidates = vec![
            cand(AgentKind::Codex, true, Some(3.0), false),
            cand(AgentKind::ClaudeCode, true, Some(100.0), true),
            cand(AgentKind::OpenCode, false, Some(0.0), false),
            cand(AgentKind::ClaudeCode, true, Some(40.0), false),
        ];
        let alts = rank_alternatives(&from, &candidates);
        assert_eq!(alts.len(), 1, "{alts:?}");
        assert_eq!(alts[0].agent, AgentKind::ClaudeCode);
        assert_eq!(alts[0].used_percent, Some(40.0));
        assert!(rank_alternatives(&from, &[]).is_empty());
    }
}
