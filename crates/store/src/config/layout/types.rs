use serde::{Deserialize, Deserializer, Serialize};

/// Sidebar width limits in logical pixels (the value is clamped, not rejected).
pub const SIDEBAR_MIN_WIDTH: u16 = 180;
pub const SIDEBAR_MAX_WIDTH: u16 = 480;
/// Upper bound of [`ResolvedLayout::sidebar_translucency`] (percent).
pub const TRANSLUCENCY_MAX: u8 = 100;

/// Well-known right-panel ids. [`PanelId`] is an open string, so a new panel
/// crate can register any other id without touching `store`.
pub mod panel_ids {
    pub const GIT: &str = "git";
    pub const CONTEXT: &str = "context";
    pub const PROCS: &str = "procs";
    pub const VIEWER: &str = "viewer";
    /// The file tree panel (`ui_viewer`).
    pub const FILES: &str = "files";
    pub const USAGE: &str = "usage";
    pub const ATTENTION: &str = "attention";
    /// The subagent map (`ui_agentmap`).
    pub const AGENTMAP: &str = "agentmap";
    /// Not a docked panel: the "Revisión" tab (diff with line notes).
    pub const REVIEW: &str = "review";
    /// Not a docked panel: the layout popover.
    pub const LAYOUT: &str = "layout";
    /// The environment panel (`ui_env`).
    pub const ENV: &str = "env";
    /// The launcher panel (`ui_launcher`).
    pub const LAUNCHER: &str = "launcher";
    /// The notes panel (`ui_notes`).
    pub const NOTES: &str = "notes";
    /// The install diagnostics panel (`ui_doctor`).
    pub const DOCTOR: &str = "doctor";
    /// The MCP explorer panel (`ui_mcp`).
    pub const MCP: &str = "mcp";
    /// The Dronte database tree panel (`ui_dronte`).
    pub const DRONTE: &str = "dronte";
    /// The chat panel and its thread list (`ui_chat`).
    pub const CHAT: &str = "chat";
    /// The settings screen (`ui_settings`).
    pub const SETTINGS: &str = "settings";
}

/// Ids of the buttons the titlebar shows by default in the unified layout, in display order.
pub const DEFAULT_TITLEBAR_BUTTONS: [&str; 9] = [
    panel_ids::GIT,
    panel_ids::FILES,
    panel_ids::PROCS,
    panel_ids::LAUNCHER,
    panel_ids::USAGE,
    panel_ids::REVIEW,
    panel_ids::AGENTMAP,
    panel_ids::ATTENTION,
    panel_ids::LAYOUT,
];

// ---------------------------------------------------------------------------
// Simple enums
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TabsPosition {
    /// Pills along the top of the main area.
    #[default]
    Top,
    /// Vertical rows inside the sidebar (requires a visible sidebar).
    Sidebar,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarSide {
    Left,
    Right,
    #[default]
    Hidden,
}

/// A block that can live in the sidebar. The order in
/// [`SidebarLayout::sections`] is the display order; a section that is not in
/// the list is switched off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarSection {
    Projects,
    Worktrees,
    Agents,
    Threads,
    Spaces,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupBy {
    Project,
    Status,
    Agent,
    #[default]
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RailVisibility {
    #[default]
    Visible,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BottomBar {
    /// Pills.
    #[default]
    Compact,
    /// Per-agent meters (5 h window + reset, weekly).
    Full,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Splits {
    #[default]
    Single,
    TwoVertical,
    TwoHorizontal,
    /// One tall pane plus two stacked (Orca style).
    OneAndTwoStacked,
    Grid2x2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    Compact,
    #[default]
    Comfortable,
}

// ---------------------------------------------------------------------------
// PanelId
// ---------------------------------------------------------------------------

/// Id of a right-panel provider (`"git"`, `"context"`, `"procs"`, `"viewer"`,
/// or anything a future panel crate registers). Always trimmed and lowercase.
/// "No panel" is expressed as `None`, written `"none"` in TOML.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct PanelId(String);

impl PanelId {
    pub fn new(id: impl AsRef<str>) -> Self {
        Self(id.as_ref().trim().to_lowercase())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `"none"` / empty -> `None`, anything else -> `Some(id)`.
    pub fn parse_slot(s: &str) -> Option<PanelId> {
        let id = PanelId::new(s);
        if id.0.is_empty() || id.0 == "none" {
            None
        } else {
            Some(id)
        }
    }
}

impl<'de> Deserialize<'de> for PanelId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(PanelId::new(String::deserialize(d)?))
    }
}
