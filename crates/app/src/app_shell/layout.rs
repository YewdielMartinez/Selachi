//! Layout and configuration: resolving the layout for the active tab, adapting it to the window
//! width, hot-reloaded config, theme changes, the layout popover, drawers / overlays, the right
//! panel's identity and dragging.
//!
//! The halves live in child modules: [`hosts`] (the zone hosts), [`panels_panel`] (the «Paneles»
//! picker), [`sync`] (zone-host sync and panel open / close / move) and [`dock`] (layout, config,
//! theme, drawers and dragging).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use gpui::{Bounds, Global, Pixels};

use super::*;

mod dock;
mod hosts;
mod panels_panel;
mod sync;
#[cfg(test)]
mod layout_tests;

pub(crate) use panels_panel::{PanelsPanel, PanelsPanelEvent, PanelsUi, panel_target_zone};
#[cfg(test)]
pub(crate) use panels_panel::PanelsMode;

/// Where each panel was opened last in the session (the palette and the picker reuse it). It is
/// memory only; [`AppShell::session_panel_zones`] exports it to [`SessionState`] and
/// [`AppShell::apply_panel_zones`] restores it (the session's capture/restore wires the two).
#[derive(Default)]
pub(crate) struct PanelPlacement {
    last: RefCell<HashMap<PanelId, PanelZone>>,
}

impl Global for PanelPlacement {}

impl PanelPlacement {
    pub(crate) fn zone_of(&self, id: &PanelId) -> Option<PanelZone> {
        self.last.borrow().get(id).copied()
    }

    pub(crate) fn remember(&self, id: PanelId, zone: PanelZone) {
        self.last.borrow_mut().insert(id, zone);
    }

    /// The panel was closed: forget its zone so a restored session does not reopen it.
    pub(crate) fn forget(&self, id: &PanelId) {
        self.last.borrow_mut().remove(id);
    }

    /// The remembered zones as the session stores them (`PanelId` -> zone key).
    pub(crate) fn to_session(&self) -> BTreeMap<String, String> {
        self.last
            .borrow()
            .iter()
            .map(|(id, zone)| (id.as_str().to_string(), zone_key(*zone).to_string()))
            .collect()
    }

    /// Adds the zones of a restored session. A zone the provider no longer allows is filtered by
    /// [`AppShell::show_panel`]/the picker, so here only the strings are translated.
    pub(crate) fn restore(&self, zones: &BTreeMap<String, String>) {
        let mut map = self.last.borrow_mut();
        for (id, zone) in zones {
            if let Some(zone) = zone_from_key(zone) {
                map.insert(PanelId::new(id.as_str()), zone);
            }
        }
    }
}

/// The session key of a zone.
pub(crate) fn zone_key(zone: PanelZone) -> &'static str {
    match zone {
        PanelZone::Sidebar => "sidebar",
        PanelZone::Main => "main",
        PanelZone::Right => "right",
        PanelZone::Bottom => "bottom",
    }
}

/// Parses a session zone key.
pub(crate) fn zone_from_key(key: &str) -> Option<PanelZone> {
    match key {
        "sidebar" => Some(PanelZone::Sidebar),
        "main" => Some(PanelZone::Main),
        "right" => Some(PanelZone::Right),
        "bottom" => Some(PanelZone::Bottom),
        _ => None,
    }
}

/// Default share of the centre taken by the Sidebar host, and the share of its height taken by the
/// Bottom host. Kept small: both hosts are a companion to the terminal, not the whole window.
pub(crate) const SIDEBAR_HOST_RATIO: f32 = 0.24;
pub(crate) const BOTTOM_HOST_RATIO: f32 = 0.32;
/// Bounds of the `Resizable` splits that hold the Sidebar / Bottom hosts.
pub(crate) const SIDEBAR_HOST_MIN: f32 = 0.12;
pub(crate) const SIDEBAR_HOST_MAX: f32 = 0.48;
pub(crate) const BOTTOM_HOST_MIN: f32 = 0.12;
pub(crate) const BOTTOM_HOST_MAX: f32 = 0.62;

/// One item of the sync pass: zone, panel, the context it should have, the one it has and its view.
type ZoneSyncWork = (
    PanelZone,
    PanelId,
    PanelCtx,
    Option<PanelCtx>,
    Option<AnyView>,
);

/// One panel mounted in a zone host.
struct HostedPanel {
    id: PanelId,
    ctx: PanelCtx,
    /// `None` = the provider is gone (the host shows its stand-in).
    view: Option<AnyView>,
}

/// The panels of one zone host plus which one is in front. `show_terminal` is only used by the
/// Main host: `false` shows the panel, `true` brings the terminal panes back while keeping the
/// tabs in the strip.
#[derive(Default)]
struct ZoneHostState {
    panels: Vec<HostedPanel>,
    active: usize,
    show_terminal: bool,
    /// Keyboard focus of the host (created on the first open).
    focus: Option<FocusHandle>,
}

impl ZoneHostState {
    fn active_panel(&self) -> Option<&HostedPanel> {
        self.panels.get(self.active).or_else(|| self.panels.first())
    }
}

/// The panels mounted in the Sidebar / Main / Bottom / Right hosts. It is shell state (one per
/// window), not a gpui global. One entry per zone, plus the split ratios the session stores.
pub(crate) struct PanelHosts {
    sidebar: RefCell<ZoneHostState>,
    main: RefCell<ZoneHostState>,
    bottom: RefCell<ZoneHostState>,
    right: RefCell<ZoneHostState>,
    sidebar_ratio: RefCell<f32>,
    bottom_ratio: RefCell<f32>,
    /// The "move to…" menu opened from a host header; at most one.
    pub(crate) move_menu: RefCell<Option<PanelMoveMenu>>,
    /// Measured axis of the chat dock's split container (`None` until the first paint): width for
    /// a side dock, height for a bottom one. Lets the dock convert its persisted px to ratios.
    pub(super) dock_w: Rc<Cell<f32>>,
    pub(super) dock_h: Rc<Cell<f32>>,
}

impl Default for PanelHosts {
    fn default() -> Self {
        Self {
            sidebar: RefCell::new(ZoneHostState::default()),
            main: RefCell::new(ZoneHostState {
                // The terminal panes show first; the tab strip appears with the first panel.
                show_terminal: true,
                ..ZoneHostState::default()
            }),
            bottom: RefCell::new(ZoneHostState::default()),
            right: RefCell::new(ZoneHostState::default()),
            sidebar_ratio: RefCell::new(SIDEBAR_HOST_RATIO),
            bottom_ratio: RefCell::new(BOTTOM_HOST_RATIO),
            move_menu: RefCell::new(None),
            dock_w: Rc::new(Cell::new(0.0)),
            dock_h: Rc::new(Cell::new(0.0)),
        }
    }
}

/// The "move to…" menu of a hosted panel: which panel, where it is now and where to anchor the
/// card (the click of its header button).
pub(crate) struct PanelMoveMenu {
    pub(crate) id: PanelId,
    pub(crate) zone: PanelZone,
    pub(crate) anchor: Bounds<Pixels>,
    pub(crate) focus: FocusHandle,
}
