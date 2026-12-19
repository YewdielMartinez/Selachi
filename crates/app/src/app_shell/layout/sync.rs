//! Zone-host sync, opening / closing / moving panels, the panel-zone session state and the picker's
//! entry points. Moved out of `layout.rs`.

use super::*;
use gpui::{Bounds, point, size};
use ui_kit::Side;

impl AppShell {
    // ------------------------------------------------------------------------------------
    // Panel selector (rail button, Ctrl+Shift+P, the palette)
    // ------------------------------------------------------------------------------------

    /// Creates the picker entity and the placement memory. Called once when the shell mounts its
    /// panels; the `Ctrl+Shift+P` chord itself is bound by `keybindings` (`panels.toggle`).
    pub(in crate::app_shell) fn init_panels_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.try_global::<PanelsUi>().is_some() {
            return;
        }
        let picker = cx.new(|cx| PanelsPanel::new(self.theme, cx));
        cx.set_global(PanelsUi {
            panel: picker.clone(),
        });
        if cx.try_global::<PanelPlacement>().is_none() {
            cx.set_global(PanelPlacement::default());
        }
        self._subs.push(cx.subscribe_in(
            &picker,
            window,
            |this, _, event: &PanelsPanelEvent, window, cx| match event {
                PanelsPanelEvent::Open(id) => this.show_panel(id.clone(), window, cx),
                PanelsPanelEvent::OpenIn(id, zone) => {
                    this.show_panel_in(id.clone(), *zone, window, cx)
                }
            },
        ));
    }

    /// `Ctrl+Shift+P`: open the picker centered (a modal [`Dialog`]), or close it.
    pub(crate) fn toggle_panels_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_panels_picker_at(None, Side::Bottom, window, cx);
    }

    /// A rail / titlebar button: open the picker anchored to `anchor` (below a top-bar button, to
    /// the right of a rail one), or close it. `None` falls back to the centered modal.
    pub(crate) fn toggle_panels_picker_at(
        &mut self,
        anchor: Option<Bounds<Pixels>>,
        side: Side,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = cx.try_global::<PanelsUi>().map(|ui| ui.panel.clone()) else {
            return;
        };
        if picker.read(cx).is_open() {
            picker.update(cx, |p, cx| p.close(cx));
        } else {
            self.close_layout_panel(cx);
            self.chrome.titlebar.update(cx, |t, cx| t.close_menus(cx));
            match anchor {
                Some(anchor) => picker.update(cx, |p, cx| p.open_at(anchor, side, window, cx)),
                None => picker.update(cx, |p, cx| p.open_centered(window, cx)),
            }
        }
        self.refresh(cx);
    }

    /// Opens the picker without toggling (the `SELACHI_DEMO=panels` screenshot). Plain `panels`
    /// is the centered modal (`Ctrl+Shift+P`); `SELACHI_DEMO_PANELS=anchored` opens it against the
    /// titlebar button so the anchored look can be captured too.
    pub(crate) fn open_panels_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if cx.try_global::<PanelsUi>().is_none() {
            return;
        }
        // Screenshot demo of the zone hosts: `SELACHI_DEMO=panels` plus
        // `SELACHI_DEMO_PANELS=sidebar|bottom|main|all` (no synthetic input).
        if let Ok(name) = std::env::var("SELACHI_DEMO_PANELS") {
            let specs: &[(&str, PanelZone)] = match name.as_str() {
                "sidebar" => &[(ui_notes::PANEL_ID, PanelZone::Sidebar)],
                "bottom" => &[(ui_http::PANEL_ID, PanelZone::Bottom)],
                "main" => &[(ui_git::PANEL_ID, PanelZone::Main)],
                "right" => &[
                    (ui_notes::PANEL_ID, PanelZone::Right),
                    (ui_http::PANEL_ID, PanelZone::Right),
                ],
                "all" => &[
                    (ui_notes::PANEL_ID, PanelZone::Sidebar),
                    (ui_http::PANEL_ID, PanelZone::Bottom),
                    (ui_git::PANEL_ID, PanelZone::Main),
                ],
                _ => &[],
            };
            if !specs.is_empty() {
                if let Some((w, h)) = std::env::var("SELACHI_DEMO_SIZE")
                    .ok()
                    .as_deref()
                    .and_then(|v| v.split_once('x'))
                    .and_then(|(w, h)| {
                        Some((w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?))
                    })
                {
                    window.resize(gpui::size(gpui::px(w), gpui::px(h)));
                }
                self.close_layout_panel(cx);
                for (id, zone) in specs {
                    self.show_panel_in(PanelId::new(*id), *zone, window, cx);
                }
                self.refresh(cx);
                return;
            }
        }
        self.close_layout_panel(cx);
        self.chrome.titlebar.update(cx, |t, cx| t.close_menus(cx));
        let anchored = matches!(
            std::env::var("SELACHI_DEMO_PANELS").as_deref(),
            Ok("anchored")
        );
        if !anchored {
            if let Some(picker) = cx.try_global::<PanelsUi>().map(|ui| ui.panel.clone()) {
                picker.update(cx, |p, cx| p.open_centered(window, cx));
                if let Ok(query) = std::env::var("SELACHI_DEMO_QUERY") {
                    picker.update(cx, |p, cx| p.set_query(&query, cx));
                }
            }
            self.refresh(cx);
            return;
        }
        // The demo runs before the first paint: wait two frames so the titlebar button has its
        // real bounds, then anchor to it (falling back to the rail's «Paneles» button).
        let shell = cx.entity().downgrade();
        let titlebar = self.chrome.titlebar.clone();
        window.on_next_frame(move |window, _cx| {
            window.on_next_frame(move |window, cx| {
                let anchor = titlebar
                    .read(cx)
                    .panels_button_bounds()
                    .unwrap_or_else(|| demo_panels_anchor(window));
                shell
                    .update(cx, |shell, cx| {
                        let Some(picker) = cx.try_global::<PanelsUi>().map(|ui| ui.panel.clone())
                        else {
                            return;
                        };
                        picker.update(cx, |p, cx| p.open_at(anchor, Side::Bottom, window, cx));
                        if let Ok(query) = std::env::var("SELACHI_DEMO_QUERY") {
                            picker.update(cx, |p, cx| p.set_query(&query, cx));
                        }
                        shell.refresh(cx);
                    })
                    .ok();
            });
        });
        self.refresh(cx);
    }

    /// The remembered panel zones, for the session writer.
    pub(crate) fn session_panel_zones(&self, cx: &App) -> BTreeMap<String, String> {
        cx.try_global::<PanelPlacement>()
            .map(|m| m.to_session())
            .unwrap_or_default()
    }

    /// Restores the panel zones of a saved session (before the picker is created is fine: the
    /// global is created here if missing).
    pub(crate) fn apply_panel_zones(
        &mut self,
        zones: &BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        if zones.is_empty() {
            return;
        }
        if cx.try_global::<PanelPlacement>().is_none() {
            cx.set_global(PanelPlacement::default());
        }
        cx.update_global::<PanelPlacement, _>(|m, _| m.restore(zones));
    }

    /// Restores the persisted split ratios of the Sidebar / Bottom hosts.
    pub(crate) fn apply_panel_ratios(
        &mut self,
        sidebar: Option<f32>,
        bottom: Option<f32>,
        _cx: &mut Context<Self>,
    ) {
        if sidebar.is_none() && bottom.is_none() {
            return;
        }
        if let Some(r) = sidebar {
            self.panel_hosts.set_sidebar_ratio(r);
        }
        if let Some(r) = bottom {
            self.panel_hosts.set_bottom_ratio(r);
        }
    }

    /// The panel host ratios the session writer stores.
    pub(crate) fn session_panel_ratios(&self, _cx: &App) -> (Option<f32>, Option<f32>) {
        (
            Some(self.panel_hosts.sidebar_ratio()),
            Some(self.panel_hosts.bottom_ratio()),
        )
    }

    /// Reopens, on the Sidebar / Main / Bottom hosts, the panels the session remembers there.
    pub(crate) fn restore_panel_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let zones: Vec<(PanelId, PanelZone)> = cx
            .try_global::<PanelPlacement>()
            .map(|m| {
                m.to_session()
                    .into_iter()
                    .filter_map(|(id, key)| Some((PanelId::new(id), zone_from_key(&key)?)))
                    .collect()
            })
            .unwrap_or_default();
        for (id, zone) in zones {
            let allowed = cx
                .try_global::<PanelRegistry>()
                .and_then(|r| r.get(&id))
                .is_some_and(|p| p.allowed_zones().contains(&zone));
            if allowed {
                self.open_panel_in(id, zone, window, cx);
            }
        }
    }

    /// The context a panel mounted in `zone` gets now (its real width class, the active tab's
    /// directory and the theme).
    pub(super) fn panel_ctx_for(&self, zone: PanelZone, cx: &App) -> PanelCtx {
        let class = match zone {
            PanelZone::Right => WidthClass::from_width(self.right_mounted_width()),
            PanelZone::Main | PanelZone::Bottom => self.main_class(),
            PanelZone::Sidebar => WidthClass::from_width(self.sidebar_host_width(cx)),
        };
        let mut ctx = PanelCtx::new(zone, class, self.theme);
        if let Some(i) = self.active_info(cx) {
            if let Some(cwd) = i.cwd {
                ctx = ctx.with_cwd(cwd);
            }
            if let Some(root) = i.project_root {
                ctx = ctx.with_project_root(root);
            }
        }
        ctx
    }

    /// Approximate width of the Sidebar host column (it is a ratio of the centre).
    pub(super) fn sidebar_host_width(&self, _cx: &App) -> f32 {
        let l = &self.eff.layout;
        let m = Metrics::of(l.density).margin;
        let free = (self.host.width
            - Self::rail_w(l)
            - Self::sidebar_zone_w(l, SidebarSide::Left)
            - Self::sidebar_zone_w(l, SidebarSide::Right)
            - self.right_zone_w(l)
            - 2.0 * m)
            .max(0.0);
        let ratio = self.panel_hosts.sidebar_ratio();
        free * ratio
    }

    /// Does any host panel have an out-of-date context (or no view yet)?
    pub(in crate::app_shell) fn zone_hosts_need_sync(&self, cx: &App) -> bool {
        self.panel_hosts
            .panels()
            .into_iter()
            .any(|(zone, _, ctx, view)| view.is_none() || ctx != self.panel_ctx_for(zone, cx))
    }

    /// Builds (or re-targets) every panel of the new zone hosts. Needs `&mut Window`, so it runs
    /// from `sync_window`, never from render. `true` when something changed.
    pub(in crate::app_shell) fn ensure_zone_hosts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let work: Vec<ZoneSyncWork> = self
            .panel_hosts
            .panels()
            .into_iter()
            .map(|(zone, id, stored, view)| {
                let want = self.panel_ctx_for(zone, cx);
                (zone, id, want, Some(stored), view)
            })
            .collect();
        let mut changed = false;
        for (zone, id, want, stored, view) in work {
            if view.is_some() && stored.as_ref() == Some(&want) {
                continue;
            }
            let provider = cx.try_global::<PanelRegistry>().and_then(|r| r.get(&id));
            let updated = match (&view, &provider) {
                (Some(v), Some(p)) => p.context_changed(v, &want, window, cx),
                _ => false,
            };
            let new_view = if updated {
                view
            } else {
                provider.map(|p| p.build(want.clone(), window, cx))
            };
            self.panel_hosts.set_synced(zone, &id, want, new_view);
            changed = true;
        }
        changed
    }

    /// Opens `id` in one of the Sidebar / Main / Bottom hosts (an open panel is focused, never
    /// duplicated or closed).
    pub(crate) fn open_panel_in(
        &mut self,
        id: PanelId,
        zone: PanelZone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = cx.try_global::<PanelRegistry>().and_then(|r| r.get(&id)) else {
            self.show_hint(
                Hint::text(format!("No hay ningún panel «{}»", id.as_str())),
                cx,
            );
            return;
        };
        if !provider.allowed_zones().contains(&zone) {
            self.show_hint(
                Hint::text(format!(
                    "«{}» no se puede abrir en {}",
                    provider.title(),
                    panel_api::zone_label(zone)
                )),
                cx,
            );
            return;
        }
        // A panel that moves keeps its view: unmounting it and building another would lose its
        // state and flash an empty first frame in the new host.
        let mut carried: Option<AnyView> = None;
        if let Some(open_zone) = self.panel_hosts.contains(&id)
            && open_zone != zone
        {
            carried = self.panel_hosts.take_view(open_zone, &id);
            self.panel_hosts.remove(open_zone, &id);
        }
        let focus = self
            .panel_hosts
            .focus(zone)
            .unwrap_or_else(|| cx.focus_handle());
        let ctx = self.panel_ctx_for(zone, cx);
        let view = match carried {
            Some(v) if provider.context_changed(&v, &ctx, window, cx) => v,
            _ => provider.build(ctx.clone(), window, cx),
        };
        self.panel_hosts
            .open(zone, id.clone(), ctx, Some(view), focus);
        if cx.try_global::<PanelPlacement>().is_none() {
            cx.set_global(PanelPlacement::default());
        }
        let mut moved = false;
        cx.update_global::<PanelPlacement, _>(|m, _| {
            if m.zone_of(&id) != Some(zone) {
                m.remember(id.clone(), zone);
                moved = true;
            }
        });
        if moved {
            self.mark_session_dirty(cx);
        }
        if zone == PanelZone::Right {
            self.sync_right_layout(cx);
        }
        self.refresh(cx);
        self.focus_host(zone, window, cx);
    }

    /// Opens `id` in an exact zone (the picker's "Abrir en…" and the header's "Mover a…").
    pub(crate) fn show_panel_in(
        &mut self,
        id: PanelId,
        zone: PanelZone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if zone != PanelZone::Right || self.eff.breakpoint > Breakpoint::S {
            self.open_panel_in(id, zone, window, cx);
            return;
        }
        let Some(provider) = cx.try_global::<PanelRegistry>().and_then(|r| r.get(&id)) else {
            self.show_hint(
                Hint::text(format!("No hay ningún panel «{}»", id.as_str())),
                cx,
            );
            return;
        };
        if !provider.allowed_zones().contains(&PanelZone::Right) {
            self.show_hint(
                Hint::text(format!(
                    "«{}» no se puede abrir a la derecha",
                    provider.title()
                )),
                cx,
            );
            return;
        }
        // Coming from a host: unmount it there before docking it on the right.
        if let Some(from) = self
            .panel_hosts
            .contains(&id)
            .filter(|z| *z != PanelZone::Right)
        {
            self.panel_hosts.remove(from, &id);
        }
        if !self.right_panel_active(&id) {
            self.toggle_right_panel(id.clone(), cx);
        }
        if cx.try_global::<PanelPlacement>().is_none() {
            cx.set_global(PanelPlacement::default());
        }
        let mut moved = false;
        cx.update_global::<PanelPlacement, _>(|m, _| {
            if m.zone_of(&id) != Some(PanelZone::Right) {
                m.remember(id.clone(), PanelZone::Right);
                moved = true;
            }
        });
        if moved {
            self.mark_session_dirty(cx);
        }
        self.refresh(cx);
        self.focus_zone(Zone::Right, window, cx);
    }

    /// Keeps the layout's `right_panel` in sync with the Right host's active panel, so the zone
    /// width, the glass tint and a restored session follow the tabs.
    fn sync_right_layout(&mut self, cx: &mut Context<Self>) {
        let want = self
            .panel_hosts
            .active_id(PanelZone::Right)
            .map(|id| store::PanelId::new(id.as_str()));
        if self.eff.layout.right_panel != want {
            self.tweak_global(true, cx, |l| l.right_panel = want);
        }
    }

    /// The header's close button: unmounts `id` from its host (or closes the right panel).
    pub(crate) fn close_panel_in(&mut self, zone: PanelZone, id: &PanelId, cx: &mut Context<Self>) {
        if zone == PanelZone::Right {
            let in_host = self.panel_hosts.remove(PanelZone::Right, id);
            if in_host {
                if self.panel_hosts.has_any(PanelZone::Right) {
                    self.sync_right_layout(cx);
                } else {
                    self.tweak_global(true, cx, |l| l.right_panel = None);
                }
                if let Some(m) = cx.try_global::<PanelPlacement>() {
                    m.forget(id);
                }
                self.mark_session_dirty(cx);
                self.refresh(cx);
            } else if self.right_panel_active(id) {
                self.toggle_right_panel(id.clone(), cx);
            }
            return;
        }
        let removed = self.panel_hosts.remove(zone, id);
        if !removed {
            return;
        }
        if let Some(m) = cx.try_global::<PanelPlacement>() {
            m.forget(id);
        }
        self.mark_session_dirty(cx);
        self.refresh(cx);
    }

    /// Moves an open panel to another zone (the header's "Mover a…"). It is rebuilt for the new
    /// zone, so a panel that adapts its layout by width class does not keep the old one.
    pub(crate) fn move_panel(
        &mut self,
        id: PanelId,
        to: PanelZone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from = self
            .panel_hosts
            .contains(&id)
            .or_else(|| self.right_panel_active(&id).then_some(PanelZone::Right));
        let Some(from) = from else {
            self.show_panel_in(id, to, window, cx);
            return;
        };
        if from == to {
            self.focus_host(to, window, cx);
            return;
        }
        if from == PanelZone::Right {
            if self.panel_hosts.remove(PanelZone::Right, &id) {
                if self.panel_hosts.has_any(PanelZone::Right) {
                    self.sync_right_layout(cx);
                } else {
                    self.tweak_global(true, cx, |l| l.right_panel = None);
                }
            } else if self.right_panel_active(&id) {
                self.toggle_right_panel(id.clone(), cx);
            }
        } else {
            self.panel_hosts.remove(from, &id);
        }
        self.show_panel_in(id, to, window, cx);
    }

    fn focus_host(&mut self, zone: PanelZone, window: &mut Window, cx: &mut Context<Self>) {
        if zone == PanelZone::Right {
            self.focus_zone(Zone::Right, window, cx);
            return;
        }
        let focus = self.panel_hosts.focus(zone);
        if let Some(focus) = focus {
            window.focus(&focus);
            window.focus_next();
        }
    }

    /// Makes `id` the panel in front of its host, focusing it (host tab click).
    pub(crate) fn activate_hosted_panel(
        &mut self,
        zone: PanelZone,
        id: &PanelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.panel_hosts.activate(zone, id);
        self.refresh(cx);
        self.focus_host(zone, window, cx);
    }

    /// Opens the "move to…" menu of a hosted panel, anchored at `anchor` (the click position).
    pub(crate) fn open_panel_move_menu(
        &mut self,
        id: PanelId,
        zone: PanelZone,
        anchor: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        window.focus(&focus);
        *self.panel_hosts.move_menu.borrow_mut() = Some(PanelMoveMenu {
            id,
            zone,
            anchor,
            focus: focus.clone(),
        });
        self.refresh(cx);
    }

    pub(crate) fn close_panel_move_menu(&mut self, cx: &mut Context<Self>) {
        if self.panel_hosts.move_menu_open() {
            *self.panel_hosts.move_menu.borrow_mut() = None;
            self.refresh(cx);
        }
    }

    /// The "Paneles" button (rail, or the floating one of the layouts without a rail).
    /// Shows the right panel `id` (focusing its zone), or the panel's fallback zone when it cannot
    /// live on the right. Used by the palette and the picker: an open panel is focused, never
    /// closed.
    pub(crate) fn show_panel(&mut self, id: PanelId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = cx.try_global::<PanelRegistry>().and_then(|r| r.get(&id)) else {
            self.show_hint(
                Hint::text(format!("No hay ningún panel «{}»", id.as_str())),
                cx,
            );
            return;
        };
        let zones = provider.allowed_zones();
        let remembered = cx
            .try_global::<PanelPlacement>()
            .and_then(|m| m.zone_of(&id));
        let zone = remembered
            .filter(|z| zones.contains(z))
            .or_else(|| panel_target_zone(zones));
        let Some(zone) = zone else {
            self.show_hint(
                Hint::text(format!("«{}» no declara ninguna zona", provider.title())),
                cx,
            );
            return;
        };
        if cx.try_global::<PanelPlacement>().is_none() {
            cx.set_global(PanelPlacement::default());
        }
        // Already open in one of the hosts: bring it to the front instead of duplicating it.
        if let Some(open_zone) = self.panel_hosts.contains(&id) {
            self.activate_hosted_panel(open_zone, &id, window, cx);
            return;
        }
        if remembered != Some(zone) {
            cx.update_global::<PanelPlacement, _>(|m, _| m.remember(id.clone(), zone));
            // The zone is part of the session (wired through `session_panel_zones`).
            self.mark_session_dirty(cx);
        }
        match zone {
            PanelZone::Right => self.show_panel_in(id.clone(), PanelZone::Right, window, cx),
            // The new zone hosts (Sidebar / Main / Bottom).
            other => self.open_panel_in(id, other, window, cx),
        }
    }
}

/// Anchor used by the screenshot demo when the titlebar button has not been measured yet: the
/// rail's third button (terminal, review, panels), from the rail constants.
fn demo_panels_anchor(_window: &Window) -> Bounds<Pixels> {
    let y = TITLEBAR_H + 4.0 + 2.0 * 40.0;
    Bounds::new(point(px(8.0), px(y)), size(px(36.0), px(36.0)))
}
