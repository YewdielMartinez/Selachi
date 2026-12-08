//! `PanelHosts`: the panels mounted in the Sidebar / Main / Bottom / Right zone hosts.
//! Moved out of `layout.rs`.

use super::*;

impl PanelHosts {
    fn host(&self, zone: PanelZone) -> Option<&RefCell<ZoneHostState>> {
        match zone {
            PanelZone::Sidebar => Some(&self.sidebar),
            PanelZone::Main => Some(&self.main),
            PanelZone::Bottom => Some(&self.bottom),
            PanelZone::Right => Some(&self.right),
        }
    }

    /// Every hosted panel with its zone, context and view, for the sync pass.
    pub(crate) fn panels(&self) -> Vec<(PanelZone, PanelId, PanelCtx, Option<AnyView>)> {
        let mut out = Vec::new();
        for zone in [
            PanelZone::Sidebar,
            PanelZone::Main,
            PanelZone::Bottom,
            PanelZone::Right,
        ] {
            if let Some(host) = self.host(zone) {
                let host = host.borrow();
                for panel in &host.panels {
                    out.push((
                        zone,
                        panel.id.clone(),
                        panel.ctx.clone(),
                        panel.view.clone(),
                    ));
                }
            }
        }
        out
    }

    pub(crate) fn ids(&self, zone: PanelZone) -> Vec<PanelId> {
        let Some(host) = self.host(zone) else {
            return Vec::new();
        };
        let host = host.borrow();
        host.panels.iter().map(|p| p.id.clone()).collect()
    }

    pub(crate) fn has_any(&self, zone: PanelZone) -> bool {
        self.host(zone)
            .is_some_and(|h| !h.borrow().panels.is_empty())
    }

    pub(crate) fn active_id(&self, zone: PanelZone) -> Option<PanelId> {
        let host = self.host(zone)?.borrow();
        host.active_panel().map(|p| p.id.clone())
    }

    pub(crate) fn active_view(&self, zone: PanelZone) -> Option<AnyView> {
        let host = self.host(zone)?.borrow();
        host.active_panel().and_then(|p| p.view.clone())
    }

    /// The zone of a panel opened in one of the hosts.
    pub(crate) fn contains(&self, id: &PanelId) -> Option<PanelZone> {
        [
            PanelZone::Sidebar,
            PanelZone::Main,
            PanelZone::Bottom,
            PanelZone::Right,
        ]
        .into_iter()
        .find(|&zone| self.ids(zone).iter().any(|i| i == id))
    }

    pub(crate) fn focus(&self, zone: PanelZone) -> Option<FocusHandle> {
        let host = self.host(zone)?.borrow();
        host.focus.clone()
    }

    pub(crate) fn show_terminal(&self, zone: PanelZone) -> bool {
        self.host(zone)
            .map(|h| h.borrow().show_terminal)
            .unwrap_or(true)
    }

    pub(crate) fn set_show_terminal(&self, zone: PanelZone, on: bool) {
        if let Some(host) = self.host(zone) {
            host.borrow_mut().show_terminal = on;
        }
    }

    /// Makes `id` the panel in front of its host (no-op when it is not there).
    pub(crate) fn activate(&self, zone: PanelZone, id: &PanelId) {
        let Some(host) = self.host(zone) else {
            return;
        };
        let mut host = host.borrow_mut();
        if let Some(ix) = host.panels.iter().position(|p| &p.id == id) {
            host.active = ix;
            host.show_terminal = false;
        }
    }

    pub(super) fn open(
        &self,
        zone: PanelZone,
        id: PanelId,
        ctx: PanelCtx,
        view: Option<AnyView>,
        focus: FocusHandle,
    ) {
        let Some(host) = self.host(zone) else {
            return;
        };
        let mut host = host.borrow_mut();
        host.focus.get_or_insert(focus);
        match host.panels.iter().position(|p| p.id == id) {
            Some(ix) => {
                host.panels[ix].ctx = ctx;
                host.panels[ix].view = view;
                host.active = ix;
            }
            None => {
                host.panels.push(HostedPanel { id, ctx, view });
                host.active = host.panels.len() - 1;
            }
        }
        host.show_terminal = false;
    }

    pub(super) fn set_synced(&self, zone: PanelZone, id: &PanelId, ctx: PanelCtx, view: Option<AnyView>) {
        let Some(host) = self.host(zone) else {
            return;
        };
        let mut host = host.borrow_mut();
        if let Some(panel) = host.panels.iter_mut().find(|p| &p.id == id) {
            panel.ctx = ctx;
            panel.view = view;
        }
    }

    /// The view of `id` in `zone` (`None` when it is not there or its provider is gone).
    pub(crate) fn take_view(&self, zone: PanelZone, id: &PanelId) -> Option<AnyView> {
        let host = self.host(zone)?.borrow();
        host.panels.iter().find(|p| &p.id == id)?.view.clone()
    }

    /// Removes a panel; `true` when it was there. The view (`AnyView`) and its subscriptions drop
    /// with the entry, so closing a panel frees its entity. The active index follows the list: a
    /// tab closed before the front one keeps that same panel in front instead of skipping to the
    /// next one.
    pub(crate) fn remove(&self, zone: PanelZone, id: &PanelId) -> bool {
        let Some(host) = self.host(zone) else {
            return false;
        };
        let mut host = host.borrow_mut();
        let Some(ix) = host.panels.iter().position(|p| &p.id == id) else {
            return false;
        };
        host.panels.remove(ix);
        if ix < host.active {
            host.active -= 1;
        } else {
            host.active = host.active.min(host.panels.len().saturating_sub(1));
        }
        if host.panels.is_empty() {
            host.active = 0;
            host.show_terminal = true;
        }
        true
    }

    pub(crate) fn sidebar_ratio(&self) -> f32 {
        *self.sidebar_ratio.borrow()
    }

    pub(crate) fn bottom_ratio(&self) -> f32 {
        *self.bottom_ratio.borrow()
    }

    pub(crate) fn set_sidebar_ratio(&self, ratio: f32) {
        if ratio.is_finite() {
            *self.sidebar_ratio.borrow_mut() = ratio.clamp(SIDEBAR_HOST_MIN, SIDEBAR_HOST_MAX);
        }
    }

    pub(crate) fn set_bottom_ratio(&self, ratio: f32) {
        if ratio.is_finite() {
            *self.bottom_ratio.borrow_mut() = ratio.clamp(BOTTOM_HOST_MIN, BOTTOM_HOST_MAX);
        }
    }

    /// The "move to…" menu show/close; the render code reads it from the global.
    pub(crate) fn move_menu_open(&self) -> bool {
        self.move_menu.borrow().is_some()
    }

    /// The last measured axis of the chat dock's split container.
    pub(crate) fn dock_axis(&self, right: bool) -> f32 {
        if right {
            self.dock_w.get()
        } else {
            self.dock_h.get()
        }
    }
}
