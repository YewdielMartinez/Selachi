//! Automatic compaction, decided with pure functions.
//!
//! When a thread's context passes the agent's threshold at the END of a turn, Selachi sends the
//! agent's own compaction command (Claude Code: `/compact`, which summarises the conversation in
//! place). Only Claude Code has one in the `-p` stream-json mode; the other agents get the chip
//! and no button. Never mid-turn, never twice without a new user turn, never when the user turned
//! it off for the agent or for that thread.

use agents_driver::AgentKind;

/// The command Claude Code runs to compact its conversation (sent as the user text).
pub const COMPACT_COMMAND: &str = "/compact";
/// Default threshold, percent of the context window.
pub const DEFAULT_AT_PERCENT: u8 = 75;
/// Limits the config may use for the threshold.
pub const AT_PERCENT_RANGE: std::ops::RangeInclusive<u8> = 50..=95;

/// Per-agent setting (`[agents.auto_compact.<agent>]` in the config).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactSetting {
    pub enabled: bool,
    pub at_percent: u8,
}

impl Default for CompactSetting {
    fn default() -> Self {
        Self {
            enabled: true,
            at_percent: DEFAULT_AT_PERCENT,
        }
    }
}

impl CompactSetting {
    /// The threshold kept inside [`AT_PERCENT_RANGE`].
    pub fn threshold(&self) -> f32 {
        self.at_percent
            .clamp(*AT_PERCENT_RANGE.start(), *AT_PERCENT_RANGE.end()) as f32
    }
}

/// What the composer's chip says about the context of a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chip {
    /// Context used, rounded percent.
    pub percent: u32,
    /// The last compaction is the latest thing that happened: "· compactado".
    pub compacted: bool,
    /// Offer the "Compactar ahora" button (over the threshold, not automatic, native).
    pub can_compact: bool,
    /// Over the threshold and the automatic compaction runs at the end of the next turn.
    pub automatic: bool,
}

/// The chip for a thread. `None` only under the threshold. Over it: "compactado" right after a
/// compaction, the button when the user must compact by hand, a plain reading while the automatic
/// compaction is pending (it runs at the end of the next turn), and a notice without a native
/// compaction.
pub fn chip(f: &CompactFacts) -> Option<Chip> {
    let percent = f.percent?;
    let percent = percent.round().clamp(0.0, 100.0) as u32;
    if f.compacted_at_turn == Some(f.turns) {
        return Some(Chip {
            percent,
            compacted: true,
            can_compact: false,
            automatic: false,
        });
    }
    if !over_threshold(f) {
        return None;
    }
    let automatic = decide(f) == CompactDecision::Auto;
    Some(Chip {
        percent,
        compacted: false,
        can_compact: !automatic && f.native,
        automatic,
    })
}

/// Whether Selachi can ask `agent` to compact its own context.
pub fn native_compact(agent: &AgentKind) -> bool {
    matches!(agent, AgentKind::ClaudeCode)
}

/// Everything the decision looks at, read from the thread at the end of a turn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompactFacts {
    /// A turn is still running (the decision waits for the end).
    pub busy: bool,
    /// Context used, percent of the window; `None` while the agent has not reported one.
    pub percent: Option<f32>,
    /// User turns so far (the compaction command itself counts as one).
    pub turns: usize,
    /// `turns` right after the last compaction Selachi sent.
    pub compacted_at_turn: Option<usize>,
    pub native: bool,
    pub setting: CompactSetting,
    /// The user turned auto-compaction off for this thread.
    pub thread_off: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactDecision {
    /// Nothing to do.
    None,
    /// Send the agent's compaction command now.
    Auto,
    /// Over the threshold but not sent automatically: the chip offers the button (when the agent
    /// can compact at all).
    Suggest,
}

/// Over the threshold, with a known context and no turn running.
pub fn over_threshold(f: &CompactFacts) -> bool {
    !f.busy && f.percent.is_some_and(|p| p >= f.setting.threshold())
}

/// The decision for a thread at the end of a turn.
pub fn decide(f: &CompactFacts) -> CompactDecision {
    if !over_threshold(f) {
        return CompactDecision::None;
    }
    // No new user turn since the last compaction: a second one would not free anything.
    if f.compacted_at_turn == Some(f.turns) {
        return CompactDecision::None;
    }
    if f.setting.enabled && !f.thread_off && f.native {
        CompactDecision::Auto
    } else {
        CompactDecision::Suggest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> CompactFacts {
        CompactFacts {
            busy: false,
            percent: Some(78.0),
            turns: 5,
            compacted_at_turn: None,
            native: true,
            setting: CompactSetting::default(),
            thread_off: false,
        }
    }

    #[test]
    fn defaults_are_on_at_seventy_five() {
        let s = CompactSetting::default();
        assert!(s.enabled);
        assert_eq!(s.at_percent, 75);
        assert_eq!(s.threshold(), 75.0);
    }

    #[test]
    fn the_threshold_is_clamped_to_the_allowed_range() {
        let low = CompactSetting {
            enabled: true,
            at_percent: 3,
        };
        let high = CompactSetting {
            enabled: true,
            at_percent: 200,
        };
        assert_eq!(low.threshold(), 50.0);
        assert_eq!(high.threshold(), 95.0);
    }

    #[test]
    fn auto_when_over_the_threshold_at_the_end_of_a_turn() {
        assert_eq!(decide(&facts()), CompactDecision::Auto);
    }

    #[test]
    fn nothing_under_the_threshold_or_without_a_reading() {
        let mut f = facts();
        f.percent = Some(74.9);
        assert_eq!(decide(&f), CompactDecision::None);
        f.percent = None;
        assert_eq!(decide(&f), CompactDecision::None);
    }

    #[test]
    fn never_in_the_middle_of_a_turn() {
        let mut f = facts();
        f.busy = true;
        assert_eq!(decide(&f), CompactDecision::None);
        assert!(!over_threshold(&f));
    }

    #[test]
    fn no_second_compaction_without_new_turns() {
        let mut f = facts();
        f.compacted_at_turn = Some(f.turns);
        assert_eq!(decide(&f), CompactDecision::None);
        // a new user turn re-enables it
        f.turns += 1;
        assert_eq!(decide(&f), CompactDecision::Auto);
    }

    #[test]
    fn switched_off_for_the_agent_or_the_thread_only_suggests() {
        let mut f = facts();
        f.setting.enabled = false;
        assert_eq!(decide(&f), CompactDecision::Suggest);
        let mut g = facts();
        g.thread_off = true;
        assert_eq!(decide(&g), CompactDecision::Suggest);
    }

    #[test]
    fn an_agent_without_native_compaction_only_gets_the_chip() {
        let mut f = facts();
        f.native = false;
        assert_eq!(decide(&f), CompactDecision::Suggest);
    }

    #[test]
    fn the_chip_shows_over_the_threshold_with_the_button_only_when_it_is_manual() {
        // automatic and over: a plain reading, the compaction is coming at the end of the turn
        let a = chip(&facts()).unwrap();
        assert!(a.automatic && !a.can_compact && !a.compacted);
        // switched off: the button
        let mut manual = facts();
        manual.thread_off = true;
        let c = chip(&manual).unwrap();
        assert_eq!((c.percent, c.can_compact, c.compacted), (78, true, false));
        // an agent without native compaction: the notice, never a button
        let mut codex = facts();
        codex.native = false;
        let c = chip(&codex).unwrap();
        assert!(!c.can_compact && !c.compacted);
        // under the threshold: no chip
        let mut low = facts();
        low.percent = Some(20.0);
        assert_eq!(chip(&low), None);
        // just compacted: "· compactado" even if the reading has not dropped yet
        let mut done = facts();
        done.compacted_at_turn = Some(done.turns);
        let c = chip(&done).unwrap();
        assert!(c.compacted && !c.can_compact);
    }

    #[test]
    fn only_claude_code_has_a_native_compaction() {
        assert!(native_compact(&AgentKind::ClaudeCode));
        assert!(!native_compact(&AgentKind::Codex));
        assert!(!native_compact(&AgentKind::OpenCode));
    }
}
