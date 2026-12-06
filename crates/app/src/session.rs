//! Session restore (docs/PLAN.md A5): the shape of the window, saved as the `session_layout` JSON
//! of the state database and restored on the next launch.
//!
//! What is saved: the tabs (kind, working directory, title override), which tab each split pane
//! shows, the active pane, the split ratios and the sidebar / right panel widths. **Never**:
//! scrollback, environment variables or anything the shells printed. The module is pure (no gpui)
//! so the JSON round trip and the validation are unit tested.
//!
//! `[session] restore = true|false` in `config.toml` (`store::Config::session`) turns the restore
//! off. Terminals and chat threads are saved (a chat tab is just its thread id: the messages live in
//! `chat.db`, and reopening a thread starts no agent); viewer tabs are files that reopen in one
//! click. Also saved: whether the sidebar was folded to icons (Ctrl+B).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Format version, so a future shape can be told apart.
pub const VERSION: u32 = 1;
/// Most tabs a restore will open (a corrupt file must not fork-bomb the machine).
const MAX_TABS: usize = 32;

/// What kind of tab to reopen. Unknown kinds fail the parse of the whole session (a newer file
/// read by an older build starts fresh).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TabKind {
    Terminal,
    /// A chat thread (`SavedTab::thread`).
    Chat,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    pub kind: TabKind,
    pub cwd: Option<PathBuf>,
    /// User-chosen title (terminals; chat tabs are titled by their thread). `None` = the
    /// automatic title (the folder or the shell name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `chat_core::ThreadId` of a chat tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<i64>,
}

impl SavedTab {
    pub fn terminal(cwd: Option<PathBuf>) -> Self {
        Self {
            kind: TabKind::Terminal,
            cwd,
            title: None,
            thread: None,
        }
    }

    pub fn chat(thread: i64, cwd: Option<PathBuf>) -> Self {
        Self {
            kind: TabKind::Chat,
            cwd,
            title: None,
            thread: Some(thread),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
    pub v: u32,
    pub tabs: Vec<SavedTab>,
    /// Per split pane: index into `tabs` of the tab it shows.
    pub panes: Vec<Option<usize>>,
    /// The focused pane (its tab is "the active tab").
    pub focused: usize,
    pub ratio_x: f32,
    pub ratio_y: f32,
    pub sidebar_w: Option<u16>,
    pub right_w: Option<f32>,
    /// Ctrl+B: the sidebar was folded to its icon column.
    #[serde(default)]
    pub sidebar_collapsed: bool,
    /// The zone each panel was last opened in (`PanelId` -> `sidebar` / `main` / `right` /
    /// `bottom`). The picker prefers it when the provider still allows it; unknown keys and zones
    /// are ignored on load, and a session saved before this field reads as empty. It is also what
    /// reopens the panels of the Sidebar / Main / Bottom hosts on the next launch.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub panel_zones: BTreeMap<String, String>,
    /// Share of the centre width taken by the Sidebar panel host (the `Resizable` split).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_sidebar_ratio: Option<f32>,
    /// Share of the centre height taken by the Bottom panel host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_bottom_ratio: Option<f32>,
}

impl SessionState {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Parses and sanitises a saved session; `None` when it is unusable (corrupt, other version,
    /// no tab left).
    pub fn from_json(json: &str) -> Option<Self> {
        let mut s: SessionState = serde_json::from_str(json).ok()?;
        if s.v != VERSION {
            return None;
        }
        // A chat tab without a thread id cannot be reopened.
        s.tabs
            .retain(|t| t.kind != TabKind::Chat || t.thread.is_some());
        s.tabs.truncate(MAX_TABS);
        if s.tabs.is_empty() {
            return None;
        }
        let n = s.tabs.len();
        for p in &mut s.panes {
            if p.is_some_and(|i| i >= n) {
                *p = None;
            }
        }
        // A tab can be shown by one pane only.
        let mut seen = vec![false; n];
        for p in &mut s.panes {
            if let Some(i) = *p {
                if seen[i] {
                    *p = None;
                } else {
                    seen[i] = true;
                }
            }
        }
        if s.panes.is_empty() {
            s.panes.push(Some(0));
        }
        s.focused = s.focused.min(s.panes.len() - 1);
        let finite = |r: f32| if r.is_finite() { r } else { 0.5 };
        s.ratio_x = finite(s.ratio_x);
        s.ratio_y = finite(s.ratio_y);
        s.right_w = s.right_w.filter(|w| w.is_finite());
        let ratio = |r: Option<f32>| r.filter(|v| v.is_finite()).map(|v| v.clamp(0.05, 0.95));
        s.panel_sidebar_ratio = ratio(s.panel_sidebar_ratio);
        s.panel_bottom_ratio = ratio(s.panel_bottom_ratio);
        // Only the four real zones, with a non-empty panel id: a corrupt map must not reach the
        // picker.
        s.panel_zones
            .retain(|id, zone| !id.is_empty() && is_zone(zone));
        Some(s)
    }
}

/// A valid zone key of [`SessionState::panel_zones`].
fn is_zone(zone: &str) -> bool {
    matches!(zone, "sidebar" | "main" | "right" | "bottom")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SessionState {
        SessionState {
            v: VERSION,
            tabs: vec![
                SavedTab::terminal(Some(PathBuf::from("C:\\proj\\a"))),
                SavedTab {
                    title: Some("build".into()),
                    ..SavedTab::terminal(None)
                },
                SavedTab::chat(7, Some(PathBuf::from("C:\\proj\\c"))),
            ],
            panes: vec![Some(1), Some(0)],
            focused: 1,
            ratio_x: 0.4,
            ratio_y: 0.5,
            sidebar_w: Some(300),
            right_w: Some(380.0),
            sidebar_collapsed: true,
            panel_zones: BTreeMap::from([
                ("git".to_string(), "right".to_string()),
                ("notes".to_string(), "bottom".to_string()),
            ]),
            panel_sidebar_ratio: Some(0.28),
            panel_bottom_ratio: Some(0.35),
        }
    }

    #[test]
    fn round_trip() {
        let s = sample();
        assert_eq!(SessionState::from_json(&s.to_json()), Some(s));
    }

    #[test]
    fn json_has_no_scrollback_or_env() {
        let j = sample().to_json();
        for forbidden in ["scrollback", "env", "output", "history"] {
            assert!(!j.contains(forbidden), "{forbidden} in {j}");
        }
    }

    #[test]
    fn corrupt_or_foreign_json_is_rejected() {
        assert!(SessionState::from_json("").is_none());
        assert!(SessionState::from_json("{").is_none());
        assert!(SessionState::from_json("{\"tabs\":[1]}").is_none());
        let mut s = sample();
        s.v = 99;
        assert!(SessionState::from_json(&s.to_json()).is_none());
        s.v = VERSION;
        s.tabs.clear();
        assert!(SessionState::from_json(&s.to_json()).is_none());
    }

    #[test]
    fn indexes_are_sanitised() {
        let mut s = sample();
        s.panes = vec![Some(7), Some(2), Some(2)];
        s.focused = 9;
        let back = SessionState::from_json(&s.to_json()).unwrap();
        assert_eq!(back.panes, vec![None, Some(2), None]);
        assert_eq!(back.focused, 2);
    }

    #[test]
    fn chat_tabs_keep_their_thread_and_orphans_are_dropped() {
        let mut s = sample();
        s.tabs.push(SavedTab {
            thread: None,
            ..SavedTab::chat(0, None)
        });
        let back = SessionState::from_json(&s.to_json()).unwrap();
        assert_eq!(
            back.tabs.len(),
            3,
            "the chat tab without a thread is dropped"
        );
        assert_eq!(back.tabs[2].thread, Some(7));
        assert_eq!(back.tabs[2].kind, TabKind::Chat);
    }

    #[test]
    fn a_user_title_round_trips_and_an_old_session_reads_it_as_none() {
        let mut s = sample();
        s.tabs = vec![SavedTab {
            title: Some("build".into()),
            ..SavedTab::terminal(Some(PathBuf::from("C:\\proj\\a")))
        }];
        s.panes = vec![Some(0)];
        s.focused = 0;
        let back = SessionState::from_json(&s.to_json()).unwrap();
        assert_eq!(back.tabs[0].title.as_deref(), Some("build"));

        let untitled = SavedTab::terminal(Some(PathBuf::from("C:\\proj\\a")));
        assert!(
            !serde_json::to_string(&untitled).unwrap().contains("title"),
            "no title is written when there is none"
        );
        let mut s = sample();
        s.tabs = vec![SavedTab::terminal(Some(PathBuf::from("C:\\proj\\a")))];
        s.panes = vec![Some(0)];
        s.focused = 0;
        let back = SessionState::from_json(&s.to_json()).unwrap();
        assert_eq!(back.tabs[0].title, None);
    }

    #[test]
    fn sessions_saved_before_chat_still_load() {
        let old = r#"{"v":1,"tabs":[{"kind":"terminal","cwd":"C:/a"}],"panes":[0],"focused":0,"ratio_x":0.5,"ratio_y":0.5,"sidebar_w":null,"right_w":null}"#;
        let s = SessionState::from_json(old).unwrap();
        assert!(!s.sidebar_collapsed);
        assert_eq!(s.tabs[0].thread, None);
        assert!(s.panel_zones.is_empty(), "an old session has no zones");
        assert_eq!(s.panel_sidebar_ratio, None);
        assert_eq!(s.panel_bottom_ratio, None);
    }

    #[test]
    fn panel_host_ratios_round_trip_and_are_clamped() {
        let mut s = sample();
        let back = SessionState::from_json(&s.to_json()).expect("the session parses");
        assert_eq!(back.panel_sidebar_ratio, Some(0.28));
        assert_eq!(back.panel_bottom_ratio, Some(0.35));

        s.panel_sidebar_ratio = Some(99.0);
        s.panel_bottom_ratio = Some(f32::NAN);
        let back = SessionState::from_json(&s.to_json()).expect("the session parses");
        assert_eq!(back.panel_sidebar_ratio, Some(0.95));
        assert_eq!(back.panel_bottom_ratio, None);

        let mut plain = sample();
        plain.panel_sidebar_ratio = None;
        plain.panel_bottom_ratio = None;
        assert!(!plain.to_json().contains("panel_sidebar_ratio"));
        assert!(!plain.to_json().contains("panel_bottom_ratio"));
    }

    #[test]
    fn panel_zones_round_trip_and_only_real_zones_survive() {
        let mut s = sample();
        // A zone the picker can use, an unknown one and an empty id: only the first is kept.
        s.panel_zones = BTreeMap::from([
            ("git".to_string(), "sidebar".to_string()),
            ("notes".to_string(), "everywhere".to_string()),
            (String::new(), "right".to_string()),
        ]);
        let back = SessionState::from_json(&s.to_json()).expect("the session parses");
        assert_eq!(
            back.panel_zones,
            BTreeMap::from([("git".to_string(), "sidebar".to_string())])
        );
        // A session with no zones writes no key at all.
        let mut plain = sample();
        plain.panel_zones.clear();
        assert!(!plain.to_json().contains("panel_zones"));
    }

    #[test]
    fn too_many_tabs_are_cut() {
        let mut s = sample();
        s.tabs = (0..100).map(|_| SavedTab::terminal(None)).collect();
        s.panes = vec![Some(0), Some(50)];
        let back = SessionState::from_json(&s.to_json()).unwrap();
        assert_eq!(back.tabs.len(), MAX_TABS);
        assert_eq!(back.panes, vec![Some(0), None]);
    }
}
