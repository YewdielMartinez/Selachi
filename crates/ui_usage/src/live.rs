//! The "Límites de uso" cards: what the panel says about the live limits of each provider.
//!
//! Pure data, no gpui. [`build_cards`] decides, per provider, between three sources, in this order:
//!
//! 1. **Live**: the last good read from the provider's endpoint (`agents_svc::live_limits`).
//! 2. **Estimated fallback**: when the live read failed, the latest snapshots the agents wrote to
//!    the database (statusline / rollout), labelled "estimado" with the time of the last good read.
//! 3. **Official snapshots**: when live reads are switched off or the provider has no credentials,
//!    the statusline / rollout numbers as before (`oficial · hace …`).
//!
//! A provider with nothing to show (no credentials, no snapshot) has no card at all.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use agents_svc::RateLimitSnapshot;
use agents_svc::live_limits::{LimitError, LimitProvider, ProviderLimits};
use chrono::{DateTime, Local, Utc};

use crate::data::{LimitState, freshness_label, window_state};
use crate::fmt::{format_age, format_duration};

/// How often the usage panel asks the providers while it stays open.
pub const LIVE_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Longest pause between two reads after repeated failures.
pub const LIVE_MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);

/// Cards are listed in this order (Claude, Codex, then opencode Go).
pub const CARD_ORDER: [LimitProvider; 3] = [
    LimitProvider::Claude,
    LimitProvider::Codex,
    LimitProvider::OpenCodeGo,
];

/// What the model keeps per provider.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveEntry {
    /// The last successful read (kept when a later read fails).
    pub last_good: Option<ProviderLimits>,
    /// The error of the most recent read; `None` after a success.
    pub error: Option<LimitError>,
}

/// Pause before the next round of reads. `failures` is the number of consecutive rounds in which
/// some read failed for a reason worth backing off (see [`counts_as_failure`]).
pub fn live_delay(failures: u32) -> Duration {
    if failures == 0 {
        return LIVE_INTERVAL;
    }
    let factor = 1u32 << failures.min(8);
    (LIVE_INTERVAL * factor).min(LIVE_MAX_BACKOFF)
}

/// A missing credential or an expired local token is not a network problem: no backoff.
pub fn counts_as_failure(error: &LimitError) -> bool {
    !matches!(
        error,
        LimitError::NoCredentials | LimitError::Expired | LimitError::BadCredentials(_)
    )
}

/// The three levels of a window: `< 70 %` ok, `70..90 %` warning, `>= 90 %` or rate-limited danger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageTone {
    Ok,
    Warn,
    Danger,
}

pub fn usage_tone(percent: f64, rate_limited: bool) -> UsageTone {
    if rate_limited || percent >= 90.0 {
        UsageTone::Danger
    } else if percent >= 70.0 {
        UsageTone::Warn
    } else {
        UsageTone::Ok
    }
}

/// Spanish name of a window key (`five_hour` → "5 horas", `seven_day` → "Semanal"...). Unknown
/// keys of the form `<N>m` read as a length.
pub fn window_name(key: &str) -> String {
    match key {
        "five_hour" => "5 horas".to_string(),
        "seven_day" => "Semanal".to_string(),
        "seven_day_opus" => "Semanal · Opus".to_string(),
        "seven_day_sonnet" => "Semanal · Sonnet".to_string(),
        "monthly" => "Mensual".to_string(),
        "43200m" => "30 días".to_string(),
        other => match other.strip_suffix('m').and_then(|n| n.parse::<i64>().ok()) {
            Some(m) => format_duration(m * 60_000),
            None => other.to_string(),
        },
    }
}

/// `Se reinicia en 1 h 33 min`.
pub fn reset_text(resets_in_ms: i64) -> String {
    format!("Se reinicia en {}", format_duration(resets_in_ms))
}

/// `14 % usado`.
pub fn chip_text(percent: f64) -> String {
    format!("{percent:.0} % usado")
}

/// Local clock of a Unix-ms instant, `19:20`.
pub fn clock_label(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|d| d.with_timezone(&Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

/// One window of a card.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitRow {
    pub label: String,
    /// 0..=100.
    pub percent: f64,
    pub tone: UsageTone,
    /// `14 % usado`.
    pub chip: String,
    /// `Se reinicia en 1 h 33 min`, when the reset is known and still ahead.
    pub reset: Option<String>,
    pub rate_limited: bool,
}

impl LimitRow {
    fn new(label: String, percent: f64, rate_limited: bool, resets_in_ms: Option<i64>) -> Self {
        Self {
            label,
            percent,
            tone: usage_tone(percent, rate_limited),
            chip: chip_text(percent),
            reset: resets_in_ms.filter(|ms| *ms > 0).map(reset_text),
            rate_limited,
        }
    }
}

/// One provider's card.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitCard {
    pub provider: LimitProvider,
    /// `Go`, `pro`, `free`... when the provider says it.
    pub plan: Option<String>,
    /// True when every row was read from the endpoint just now (and not from the database).
    pub live: bool,
    /// Claude and Codex use undocumented endpoints: the card says so.
    pub unofficial: bool,
    /// `en línea · hace 2 min`, `estimado · última lectura 19:20`, `oficial · hace 1 h`,
    /// `consultando…`.
    pub freshness: String,
    /// The reason the live read failed, when it did (Spanish, no credential).
    pub error: Option<String>,
    pub rows: Vec<LimitRow>,
}

/// Builds the cards in [`CARD_ORDER`]. `enabled` is the set of providers whose live read is on.
pub fn build_cards(
    limits: &[RateLimitSnapshot],
    live: &HashMap<LimitProvider, LiveEntry>,
    enabled: &HashSet<LimitProvider>,
    now_ms: i64,
) -> Vec<LimitCard> {
    CARD_ORDER
        .into_iter()
        .filter_map(|p| card_for(p, limits, live.get(&p), enabled.contains(&p), now_ms))
        .collect()
}

fn card_for(
    provider: LimitProvider,
    limits: &[RateLimitSnapshot],
    entry: Option<&LiveEntry>,
    on: bool,
    now_ms: i64,
) -> Option<LimitCard> {
    let entry = entry.cloned().unwrap_or_default();
    let agent = provider.agent();
    let fallback = fallback_rows(limits, agent, now_ms);
    let db_ts = limits
        .iter()
        .filter(|s| s.agent == agent)
        .map(|s| s.ts_ms)
        .max();
    let unofficial = provider.is_unofficial();

    if let (true, Some(good), None) = (on, &entry.last_good, &entry.error) {
        return Some(LimitCard {
            provider,
            plan: good.plan.clone(),
            live: true,
            unofficial,
            freshness: format!("en línea · {}", format_age(now_ms - good.fetched_at_ms)),
            error: None,
            rows: good
                .windows
                .iter()
                .map(|w| {
                    LimitRow::new(
                        window_name(&w.key),
                        w.used_percent,
                        w.rate_limited,
                        w.resets_at_ms.map(|r| r - now_ms),
                    )
                })
                .collect(),
        });
    }

    let plan = entry.last_good.as_ref().and_then(|g| g.plan.clone());
    if let Some(err) = entry.error.as_ref().filter(|e| on && !e.is_silent()) {
        // The read failed: the database numbers stay, labelled as estimates.
        let since = entry.last_good.as_ref().map(|g| g.fetched_at_ms).or(db_ts);
        let freshness = match since {
            Some(ts) => format!("estimado · última lectura {}", clock_label(ts)),
            None => "estimado".to_string(),
        };
        return Some(LimitCard {
            provider,
            plan,
            live: false,
            unofficial,
            freshness,
            error: Some(err.user_message().to_string()),
            rows: fallback,
        });
    }

    if !fallback.is_empty() {
        let freshness = match db_ts {
            Some(ts) => freshness_label(now_ms - ts),
            None => "sin datos oficiales".to_string(),
        };
        return Some(LimitCard {
            provider,
            plan,
            live: false,
            unofficial: false,
            freshness,
            error: None,
            rows: fallback,
        });
    }

    (on && entry.last_good.is_none() && entry.error.is_none()).then(|| LimitCard {
        provider,
        plan: None,
        live: false,
        unofficial,
        freshness: "consultando…".to_string(),
        error: None,
        rows: Vec::new(),
    })
}

/// The fresh database windows of one agent, five hours first, then weekly, then the rest.
fn fallback_rows(
    limits: &[RateLimitSnapshot],
    agent: agents_svc::Agent,
    now_ms: i64,
) -> Vec<LimitRow> {
    let keys: BTreeSet<&str> = limits
        .iter()
        .filter(|s| s.agent == agent)
        .map(|s| s.window.as_str())
        .collect();
    let mut keys: Vec<&str> = keys.into_iter().collect();
    keys.sort_by_key(|k| match *k {
        "five_hour" => 0,
        "seven_day" => 1,
        _ => 2,
    });
    keys.into_iter()
        .filter_map(|key| match window_state(limits, agent, key, now_ms) {
            LimitState::Fresh {
                percent,
                resets_in_ms,
                ..
            } => Some(LimitRow::new(
                window_name(key),
                f64::from(percent),
                false,
                resets_in_ms,
            )),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use agents_svc::Agent;
    use agents_svc::live_limits::{LiveWindow, parse_claude_usage, parse_opencode_usage};

    use super::*;

    const NOW: i64 = 1_796_400_000_000;

    fn good(windows: Vec<LiveWindow>, fetched: i64) -> ProviderLimits {
        ProviderLimits {
            provider: LimitProvider::Claude,
            plan: Some("pro".into()),
            windows,
            fetched_at_ms: fetched,
        }
    }

    fn win(key: &str, pct: f64, resets: Option<i64>, limited: bool) -> LiveWindow {
        LiveWindow {
            key: key.into(),
            used_percent: pct,
            resets_at_ms: resets,
            rate_limited: limited,
        }
    }

    fn db(
        agent: Agent,
        window: &str,
        pct: f64,
        resets: Option<i64>,
        ts: i64,
        source: &str,
    ) -> RateLimitSnapshot {
        RateLimitSnapshot {
            agent,
            ts_ms: ts,
            window: window.into(),
            used_percent: pct,
            resets_at_ms: resets,
            source: source.into(),
        }
    }

    fn all_on() -> HashSet<LimitProvider> {
        LimitProvider::ALL.into_iter().collect()
    }

    fn card(cards: &[LimitCard], p: LimitProvider) -> &LimitCard {
        cards.iter().find(|c| c.provider == p).expect("card")
    }

    fn card_absent(cards: &[LimitCard], p: LimitProvider) -> bool {
        cards.iter().all(|c| c.provider != p)
    }

    #[test]
    fn tones_follow_the_thresholds() {
        assert_eq!(usage_tone(0.0, false), UsageTone::Ok);
        assert_eq!(usage_tone(69.9, false), UsageTone::Ok);
        assert_eq!(usage_tone(70.0, false), UsageTone::Warn);
        assert_eq!(usage_tone(89.9, false), UsageTone::Warn);
        assert_eq!(usage_tone(90.0, false), UsageTone::Danger);
        assert_eq!(
            usage_tone(10.0, true),
            UsageTone::Danger,
            "rate-limited is red whatever the number"
        );
    }

    #[test]
    fn windows_are_named_and_chips_say_used() {
        assert_eq!(window_name("five_hour"), "5 horas");
        assert_eq!(window_name("seven_day"), "Semanal");
        assert_eq!(window_name("monthly"), "Mensual");
        assert_eq!(window_name("43200m"), "30 días");
        assert_eq!(window_name("seven_day_opus"), "Semanal · Opus");
        assert_eq!(window_name("60m"), "1 h");
        assert_eq!(chip_text(14.4), "14 % usado");
        assert_eq!(chip_text(99.6), "100 % usado");
    }

    #[test]
    fn reset_reads_in_spanish_with_hours_and_minutes() {
        let ms = (60 + 33) * 60_000;
        assert_eq!(reset_text(ms), "Se reinicia en 1 h 33 min");
        assert_eq!(reset_text(0), "Se reinicia en <1 min");
        let row = LimitRow::new("x".into(), 1.0, false, Some(-5));
        assert_eq!(row.reset, None, "a reset already in the past is not shown");
    }

    #[test]
    fn backoff_doubles_and_is_capped() {
        assert_eq!(live_delay(0), LIVE_INTERVAL);
        assert_eq!(live_delay(1), Duration::from_secs(600));
        assert_eq!(live_delay(2), Duration::from_secs(1200));
        assert_eq!(live_delay(3), LIVE_MAX_BACKOFF);
        assert_eq!(live_delay(50), LIVE_MAX_BACKOFF);
        assert!(!counts_as_failure(&LimitError::NoCredentials));
        assert!(!counts_as_failure(&LimitError::Expired));
        assert!(counts_as_failure(&LimitError::RateLimited));
        assert!(counts_as_failure(&LimitError::Network("x".into())));
    }

    #[test]
    fn a_good_live_read_is_the_card() {
        let mut live = HashMap::new();
        live.insert(
            LimitProvider::Claude,
            LiveEntry {
                last_good: Some(good(
                    vec![
                        win("five_hour", 25.0, Some(NOW + 93 * 60_000), false),
                        win("seven_day", 91.0, Some(NOW + 86_400_000), false),
                    ],
                    NOW - 2 * 60_000,
                )),
                error: None,
            },
        );
        let cards = build_cards(&[], &live, &all_on(), NOW);
        assert_eq!(cards.len(), 3, "Codex and opencode are pending, not absent");
        let c = card(&cards, LimitProvider::Claude);
        assert!(c.live && c.unofficial);
        assert_eq!(c.plan.as_deref(), Some("pro"));
        assert_eq!(c.freshness, "en línea · hace 2 min");
        assert_eq!(c.rows[0].label, "5 horas");
        assert_eq!(
            c.rows[0].reset.as_deref(),
            Some("Se reinicia en 1 h 33 min")
        );
        assert_eq!(c.rows[0].tone, UsageTone::Ok);
        assert_eq!(c.rows[1].tone, UsageTone::Danger);
    }

    #[test]
    fn a_failed_read_falls_back_to_the_database_labelled_estimated() {
        let mut live = HashMap::new();
        live.insert(
            LimitProvider::Claude,
            LiveEntry {
                last_good: Some(good(vec![], NOW - 60 * 60_000)),
                error: Some(LimitError::RateLimited),
            },
        );
        let limits = [db(
            Agent::Claude,
            "five_hour",
            40.0,
            Some(NOW + 3_600_000),
            NOW - 1000,
            "claude-statusline",
        )];
        let cards = build_cards(&limits, &live, &all_on(), NOW);
        let c = &cards[0];
        assert!(!c.live);
        assert_eq!(
            c.error.as_deref(),
            Some("demasiadas consultas, se reintenta más tarde")
        );
        assert!(
            c.freshness.starts_with("estimado · última lectura "),
            "{}",
            c.freshness
        );
        assert_eq!(c.rows.len(), 1, "the database window still shows");
        assert_eq!(c.rows[0].percent, 40.0);
    }

    #[test]
    fn expired_claude_says_how_to_fix_it() {
        let mut live = HashMap::new();
        live.insert(
            LimitProvider::Claude,
            LiveEntry {
                last_good: None,
                error: Some(LimitError::Expired),
            },
        );
        let cards = build_cards(&[], &live, &all_on(), NOW);
        let c = card(&cards, LimitProvider::Claude);
        assert_eq!(
            c.error.as_deref(),
            Some("sesión caducada, abre Claude Code")
        );
        assert!(c.rows.is_empty());
    }

    #[test]
    fn without_credentials_a_provider_is_simply_absent_or_uses_snapshots() {
        let mut live = HashMap::new();
        live.insert(
            LimitProvider::OpenCodeGo,
            LiveEntry {
                last_good: None,
                error: Some(LimitError::NoCredentials),
            },
        );
        assert!(card_absent(
            &build_cards(&[], &live, &all_on(), NOW),
            LimitProvider::OpenCodeGo
        ));

        // Claude has statusline numbers: they show, as official, with no error text.
        // Without a reset time a snapshot is trusted for 30 minutes only.
        let limits = [db(
            Agent::Claude,
            "seven_day",
            12.0,
            None,
            NOW - 10 * 60_000,
            "claude-statusline",
        )];
        let cards = build_cards(&limits, &live, &all_on(), NOW);
        let c = card(&cards, LimitProvider::Claude);
        assert_eq!(c.error, None);
        assert_eq!(c.freshness, "oficial · hace 10 min");

        // An hour-old one without a reset is no longer shown: the card waits for a read.
        let old = [db(
            Agent::Claude,
            "seven_day",
            12.0,
            None,
            NOW - 3_600_000,
            "claude-statusline",
        )];
        let cards = build_cards(&old, &live, &all_on(), NOW);
        assert_eq!(
            card(&cards, LimitProvider::Claude).freshness,
            "consultando…"
        );
    }

    #[test]
    fn switched_off_providers_never_show_an_error_or_a_pending_card() {
        let none_on = HashSet::new();
        assert!(build_cards(&[], &HashMap::new(), &none_on, NOW).is_empty());
        let mut live = HashMap::new();
        live.insert(
            LimitProvider::OpenCodeGo,
            LiveEntry {
                last_good: None,
                error: Some(LimitError::Network("x".into())),
            },
        );
        assert!(build_cards(&[], &live, &none_on, NOW).is_empty());
    }

    #[test]
    fn a_provider_switched_on_with_no_read_yet_shows_a_pending_card() {
        let cards = build_cards(&[], &HashMap::new(), &all_on(), NOW);
        assert_eq!(cards.len(), 3, "Claude, Codex and opencode Go all pending");
        assert!(cards.iter().all(|c| c.freshness == "consultando…"));
        assert_eq!(cards[0].provider, LimitProvider::Claude);
        assert_eq!(cards[2].provider, LimitProvider::OpenCodeGo);
    }

    #[test]
    fn opencode_card_has_no_unofficial_note_and_keeps_its_plan() {
        let l = parse_opencode_usage(
            r#"{"usage":{"rolling":{"percent":14,"resetsAt":"2026-12-05T19:35:31.000Z"},"weekly":{"percent":70}}}"#,
            NOW,
        )
        .unwrap();
        let mut live = HashMap::new();
        live.insert(
            LimitProvider::OpenCodeGo,
            LiveEntry {
                last_good: Some(l),
                error: None,
            },
        );
        let cards = build_cards(&[], &live, &all_on(), NOW);
        let c = card(&cards, LimitProvider::OpenCodeGo);
        assert_eq!(c.plan.as_deref(), Some("Go"));
        assert!(!c.unofficial);
        assert_eq!(c.rows[1].tone, UsageTone::Warn);
    }

    #[test]
    fn parsed_claude_windows_render_in_order() {
        let l = parse_claude_usage(
            r#"{"seven_day":{"utilization":8.5,"resets_at":null},"five_hour":{"utilization":25,"resets_at":null}}"#,
            None,
            NOW,
        )
        .unwrap();
        let mut live = HashMap::new();
        live.insert(
            LimitProvider::Claude,
            LiveEntry {
                last_good: Some(l),
                error: None,
            },
        );
        let rows = card(
            &build_cards(&[], &live, &all_on(), NOW),
            LimitProvider::Claude,
        )
        .rows
        .clone();
        assert_eq!(
            rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
            ["5 horas", "Semanal"]
        );
        assert!(rows.iter().all(|r| r.reset.is_none()));
    }

    #[test]
    fn clock_label_is_hh_mm() {
        let s = clock_label(NOW);
        assert_eq!(s.len(), 5);
        assert_eq!(&s[2..3], ":");
    }
}
