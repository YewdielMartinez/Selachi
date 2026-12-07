//! Layout and configuration: resolving the layout for the active tab, adapting it to the window
//! width, hot-reloaded config, theme changes, the layout popover, drawers / overlays, the right
//! panel's identity and dragging.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use gpui::{Bounds, EventEmitter, Global, MouseButton, Pixels, Styled, point, size};
use ui_kit::{
    Align, Button, Card, CommandGroup, CommandItem, CommandPalette, Icon, ListRow, Positioned,
    ScrollArea, Side, TextField, TextFieldEvent, text_field::act as tf_act,
};

use super::*;
use crate::layout_host::{LayoutPanelArgs, build_layout_panel};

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

    fn open(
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

    fn set_synced(&self, zone: PanelZone, id: &PanelId, ctx: PanelCtx, view: Option<AnyView>) {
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

    /// Removes a panel; `true` when it was there. The active index follows the list.
    pub(crate) fn remove(&self, zone: PanelZone, id: &PanelId) -> bool {
        let Some(host) = self.host(zone) else {
            return false;
        };
        let mut host = host.borrow_mut();
        let Some(ix) = host.panels.iter().position(|p| &p.id == id) else {
            return false;
        };
        host.panels.remove(ix);
        host.active = host.active.min(host.panels.len().saturating_sub(1));
        if host.panels.is_empty() {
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

/// The panel selector (rail button / `Ctrl+Shift+P`): a floating «Paneles» card over the window.
pub(crate) struct PanelsUi {
    pub(crate) panel: Entity<PanelsPanel>,
}

impl Global for PanelsUi {}

/// What the picker asks of the shell.
pub(crate) enum PanelsPanelEvent {
    /// The user picked a panel: show it (never toggle it closed).
    Open(PanelId),
    /// The user picked a zone of the «Abrir en…» row: mount it there.
    OpenIn(PanelId, PanelZone),
}

/// The first zone in the preference order that `zones` allows: Right, Sidebar, Main, Bottom.
pub(crate) fn panel_target_zone(zones: &[PanelZone]) -> Option<PanelZone> {
    [
        PanelZone::Right,
        PanelZone::Sidebar,
        PanelZone::Main,
        PanelZone::Bottom,
    ]
    .into_iter()
    .find(|z| zones.contains(z))
}

/// Stable order of the zones in the picker groups.
fn zone_order(zone: PanelZone) -> usize {
    match zone {
        PanelZone::Sidebar => 0,
        PanelZone::Main => 1,
        PanelZone::Right => 2,
        PanelZone::Bottom => 3,
    }
}

impl AppShell {
    // ------------------------------------------------------------------------------------
    // Layout and configuration
    // ------------------------------------------------------------------------------------

    /// Re-resolves the layout for the active tab's directory. Animates the zones when it changed.
    pub(super) fn recompute_layout(&mut self, animate: bool, cx: &mut Context<Self>) {
        let cwd = self
            .active_cwd(cx)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let new = self.config.layout_for(&cwd);
        if new == self.layout {
            return;
        }
        self.layout = new;
        self.apply_adapted(animate, cx);
        self.refresh(cx);
    }

    /// Adapts the intent to the window width. Crossing a breakpoint (or a layout change) runs one
    /// 200 ms zone transition; resizing inside a class changes nothing here, so no per-pixel work.
    pub(super) fn apply_adapted(&mut self, animate: bool, cx: &mut Context<Self>) {
        let new = adapt_for_shell(&self.layout, self.host.width, self.sidebar_collapsed);
        if new == self.eff {
            return;
        }
        let old = std::mem::replace(&mut self.eff, new);
        if old.breakpoint != self.eff.breakpoint {
            self.drawer.open = None;
            self.chrome.titlebar.update(cx, |t, cx| t.close_menus(cx));
        }
        ui_kit::set_reduced_motion(self.layout.reduced_motion);
        if animate && !self.layout.reduced_motion {
            self.anim.transition = Some(Transition {
                from: old.layout,
                elapsed: Duration::ZERO,
            });
            // Redraws the shell once per frame while the zones animate, then drops the transition
            // state (and the oversized, clipped zone contents) at its end, with one last redraw.
            self.anim.task = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(ANIM_FRAME).await;
                    let running = this
                        .update(cx, |shell, cx| {
                            let Some(t) = shell.anim.transition.as_mut() else {
                                return false;
                            };
                            t.elapsed += ANIM_FRAME;
                            if t.elapsed >= TRANSITION_KEEP {
                                shell.anim.transition = None;
                            }
                            shell.refresh(cx);
                            shell.anim.transition.is_some()
                        })
                        .unwrap_or(false);
                    if !running {
                        break;
                    }
                }
            }));
        } else {
            self.anim.task = None;
            self.anim.transition = None;
        }
        let all = self.tab_ids();
        self.splits
            .panes
            .resize(pane_count(self.layout.splits), &all);
        self.splits
            .panes
            .clamp_focus(pane_count(self.eff.layout.splits));
        let dedupe = dedupes_usage(&self.eff);
        self.status
            .update(cx, |s, cx| s.set_dedupe_usage(dedupe, cx));
    }

    /// The window was resized (the bounds observer): re-adapt when the width class changed.
    pub(super) fn on_resize(&mut self, width: f32, cx: &mut Context<Self>) {
        if (width - self.host.width).abs() < 0.5 {
            return;
        }
        self.host.width = width;
        self.apply_adapted(true, cx);
        self.refresh(cx);
    }

    pub(super) fn on_config_event(&mut self, event: ConfigEvent, cx: &mut Context<Self>) {
        match event {
            ConfigEvent::Reloaded { config, warnings } => {
                for w in warnings {
                    log::warn!("config.toml: {w}");
                }
                // Our own save coming back: nothing to do.
                if let Some(i) = self
                    .cfg_save
                    .echoes
                    .iter()
                    .position(|l| *l == config.layout)
                {
                    self.cfg_save.echoes.remove(i);
                    return;
                }
                self.adopt_config(config.clone(), cx);
                if let Some(settings) = self.settings_view() {
                    settings.update(cx, |s, cx| s.set_config((*config).clone(), cx));
                }
            }
            ConfigEvent::Error(msg) => {
                log::warn!("config.toml is invalid, keeping the last good one: {msg}")
            }
        }
    }

    /// Runs `f` on the open layout panel (hot reload, theme and cwd changes keep it in sync).
    pub(super) fn sync_layout_panel(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(
            &mut ui_layout::LayoutPanel,
            &Config,
            Theme,
            &mut Context<ui_layout::LayoutPanel>,
        ),
    ) {
        let Some(view) = self.layout_panel.clone() else {
            return;
        };
        let Ok(panel) = view.downcast::<ui_layout::LayoutPanel>() else {
            return;
        };
        let (config, theme) = (self.config.clone(), self.theme);
        panel.update(cx, |p, cx| f(p, &config, theme, cx));
    }

    /// The active tab changed directory: the panel's "this project" scope follows.
    pub(super) fn sync_layout_panel_cwd(&mut self, cx: &mut Context<Self>) {
        if self.layout_panel.is_none() {
            return;
        }
        let cwd = self.active_cwd(cx);
        self.sync_layout_panel(cx, move |p, _, _, cx| p.set_cwd(cwd, cx));
    }

    /// Applies a layout coming from the popover (or any editor): live, then saved.
    pub fn set_layout_config(
        &mut self,
        layout: LayoutConfig,
        animate: bool,
        cx: &mut Context<Self>,
    ) {
        if self.config.layout == layout {
            return;
        }
        let mut cfg = (*self.config).clone();
        cfg.set_layout(layout);
        self.config = Arc::new(cfg);
        self.schedule_save(cx);
        self.recompute_layout(animate, cx);
        self.mark_session_dirty(cx);
        if let Some(settings) = self.settings_view() {
            let cfg = (*self.config).clone();
            settings.update(cx, |s, cx| s.set_config(cfg, cx));
        }
    }

    /// Edits the global layout (the preset plus global overrides) with `f` and stores only the
    /// difference from the preset.
    pub(super) fn tweak_global(
        &mut self,
        animate: bool,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut ResolvedLayout),
    ) {
        let mut layout = self.config.layout.clone();
        let mut target = self.config.global_layout();
        f(&mut target);
        layout.set_resolved(&target);
        self.set_layout_config(layout, animate, cx);
    }

    /// Saves `config.toml` 400 ms after the last change, one write at a time: the sliders of the
    /// layout panel emit on every move.
    pub(super) fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.cfg_save.echoes.push(self.config.layout.clone());
        if self.cfg_save.echoes.len() > 8 {
            self.cfg_save.echoes.remove(0);
        }
        self.cfg_save.dirty = true;
        self.arm_save(cx);
    }

    /// (Re)starts the debounce: replacing the task restarts the timer.
    fn arm_save(&mut self, cx: &mut Context<Self>) {
        self.cfg_save.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            this.update(cx, |s, cx| {
                s.cfg_save.task = None;
                s.run_save(cx);
            })
            .ok();
        }));
    }

    fn run_save(&mut self, cx: &mut Context<Self>) {
        // A write is running: it re-arms the save when it finishes (the config moved on).
        if self.cfg_save.inflight || !self.cfg_save.dirty {
            return;
        }
        self.cfg_save.inflight = true;
        self.cfg_save.dirty = false;
        let cfg = self.config.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { cfg.save() })
                .await;
            if let Err(e) = result {
                log::warn!("could not save the layout: {e}");
            }
            this.update(cx, |s, cx| {
                s.cfg_save.inflight = false;
                // Re-arms the debounce without pushing another echo (the config did not change).
                if s.cfg_save.dirty && s.cfg_save.task.is_none() {
                    s.arm_save(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn toggle_theme(
        &mut self,
        _: &ToggleTheme,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = match self.theme.mode {
            Mode::Dark => Mode::Light,
            Mode::Light => Mode::Oled,
            Mode::Oled => Mode::Dark,
        };
        self.set_theme(themed(next, &self.config), cx);
    }

    /// Re-themes every part of the window.
    pub(super) fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        // Mode or accent: anything that differs is applied to every live view.
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        self.status.update(cx, |s, cx| s.set_theme(theme, cx));
        self.chat.update(cx, |c, cx| c.set_theme(theme, cx));
        for slot in &self.tabs {
            slot.handle.theme_changed(theme, cx);
        }
        self.sync_layout_panel(cx, |p, _, theme, cx| p.set_theme(theme, cx));
        self.palette.update(cx, |p, cx| p.set_theme(theme, cx));
        if let Some(picker) = cx.try_global::<PanelsUi>().map(|ui| ui.panel.clone()) {
            picker.update(cx, |p, cx| p.set_theme(theme, cx));
        }
        self.history_browser
            .update(cx, |b, cx| b.set_theme(theme, cx));
        if let Some(settings) = self.settings_view() {
            settings.update(cx, |s, cx| s.set_theme(theme, cx));
        }
        if let Some(ob) = self.onboarding_view() {
            ob.update(cx, |o, cx| o.set_theme(theme, cx));
        }
        self.refresh(cx);
    }

    /// A new configuration (hot reload, settings screen, wizard): layout, completion settings and
    /// theme follow it. Nothing happens for what did not change.
    pub(super) fn adopt_config(&mut self, config: Arc<Config>, cx: &mut Context<Self>) {
        let layout_moved = layout_changed(&self.config, &config);
        let icons_moved = self.config.appearance.icon_style != config.appearance.icon_style;
        let theme_moved = self.config.appearance.mode != config.appearance.mode
            || self.config.appearance.accent != config.appearance.accent
            || self.config.appearance.ui_font != config.appearance.ui_font
            || self.config.appearance.mono_font != config.appearance.mono_font
            || self.config.appearance.mono_size != config.appearance.mono_size
            || self.config.appearance.line_height != config.appearance.line_height;
        let term_settings = TermSettings::from_config(&config);
        let term_moved = cx.try_global::<TermSettings>() != Some(&term_settings);
        let completion_moved = self.config.terminal.completion != config.terminal.completion;
        let panel_config = config.layout.clone();
        let pr_moved = self.config.git.pr_status != config.git.pr_status;
        let git_confirm_moved = self.config.git.confirm_sensitive != config.git.confirm_sensitive;
        let updates_moved = self.config.updates != config.updates;
        let keys_moved = self.config.keybindings != config.keybindings;
        let chat_moved = self.config.chat != config.chat
            || self.config.agents.permission_default != config.agents.permission_default
            || self.config.agents.claude_accounts != config.agents.claude_accounts
            || self.config.agents.active_claude_account != config.agents.active_claude_account;
        let usage_moved = self.config.agents.usage_week_start != config.agents.usage_week_start
            || self.config.agents.show_estimates != config.agents.show_estimates;
        self.config = config;
        if usage_moved {
            // `[agents] usage_week_start` / `show_estimates`: monitor, status bar, sidebar and panel.
            let agents = self.config.agents.clone();
            self.usage
                .update(cx, |u, cx| u.apply_agents_config(&agents, cx));
        }
        if chat_moved {
            self.apply_copy_settings(cx);
        }
        if pr_moved {
            self.apply_pr_status(cx);
        }
        if git_confirm_moved {
            self.apply_git_confirm(cx);
        }
        if updates_moved {
            self.on_updates_config_changed(cx);
        }
        if completion_moved {
            cx.set_global(TermEnv(self.config.completion_env()));
        }
        if term_moved {
            // Cursor, copy on select and Ctrl+V act on the open terminals right away (they read
            // the global when they paint or handle input): repaint them. The shell, its profile
            // and the scrollback are read by the tabs opened from now on.
            cx.set_global(term_settings);
            for slot in &self.tabs {
                slot.handle.theme_changed(self.theme, cx);
            }
        }
        if icons_moved {
            // `[appearance] icon_style`: every window redraws with the other icon set.
            ui_settings::apply_icon_style(self.config.appearance.icon_style, cx);
        }
        if theme_moved {
            self.set_theme(theme_for(&self.config, cx.window_appearance()), cx);
        }
        if keys_moved {
            // Rebinds live: the new chords work and the old ones go quiet, no restart.
            crate::keybindings::install(cx, &self.config.keybindings);
            self.refresh_palette_actions(cx);
        }
        if layout_moved {
            self.recompute_layout(true, cx);
            self.sync_layout_panel(cx, move |p, _, _, cx| p.set_config(panel_config, cx));
        }
    }

    pub(super) fn toggle_layout_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout_panel.is_some() {
            self.layout_panel = None;
        } else {
            self.chrome
                .titlebar
                .update(cx, |t, cx| t.close_main_menu(cx));
            let shell = cx.weak_entity();
            let args = LayoutPanelArgs {
                theme: self.theme,
                layout: self.config.layout.clone(),
                cwd: self.active_cwd(cx),
                on_change: Rc::new(move |layout, cx| apply_from_panel(&shell, layout, cx)),
            };
            let view = build_layout_panel(args, window, cx);
            if let Ok(panel) = view.clone().downcast::<ui_layout::LayoutPanel>() {
                panel.read(cx).focus(window);
            }
            self.layout_panel = Some(view);
        }
        self.sync_layout_popover(cx);
    }

    pub(super) fn close_layout_panel(&mut self, cx: &mut Context<Self>) {
        if self.layout_panel.take().is_some() {
            self.sync_layout_popover(cx);
        }
    }

    /// Opening / closing the layout popover changes one field of the titlebar model: push just
    /// that (and repaint the shell for Zen's push) instead of a full `refresh`, which would rebuild
    /// every chrome model (sidebar rows, git, panels) for a popover toggle.
    fn sync_layout_popover(&mut self, cx: &mut Context<Self>) {
        let panel = self.layout_panel.clone();
        self.chrome
            .titlebar
            .update(cx, |t, cx| t.set_layout_panel(panel, cx));
        cx.notify();
    }

    // ------------------------------------------------------------------------------------
    // Panels, drawers and menus
    // ------------------------------------------------------------------------------------

    /// Is the right panel `id` showing (host tab, docked, or open as an overlay / drawer)?
    pub(super) fn right_panel_active(&self, id: &PanelId) -> bool {
        if self.panel_hosts.contains(id) == Some(PanelZone::Right) {
            return true;
        }
        if self.eff.breakpoint <= Breakpoint::S {
            self.drawer.open == Some(Overlay::Right) && &self.drawer.right == id
        } else {
            self.layout.right_panel.as_ref().map(|p| p.as_str()) == Some(id.as_str())
        }
    }

    /// Rail / menu button of a panel: docks it on the right (a saved layout tweak), or opens it as
    /// an overlay / drawer when the window is narrow (not saved: the intent does not change).
    pub(crate) fn toggle_right_panel(&mut self, id: PanelId, cx: &mut Context<Self>) {
        // The map reads the chat database: start opening it (a no-op when it is open already).
        if id.as_str() == ui_agentmap::PANEL_ID {
            self.chat.update(cx, |c, cx| c.ensure(cx));
        }
        if self.eff.breakpoint <= Breakpoint::S {
            if self.right_panel_active(&id) {
                self.drawer.open = None;
            } else {
                self.drawer.right = id;
                self.drawer.open = Some(Overlay::Right);
            }
            self.drawer.epoch += 1;
            self.chrome
                .titlebar
                .update(cx, |t, cx| t.close_main_menu(cx));
            self.refresh(cx);
            return;
        }
        // The Right host owns the zone: toggle its tab, or replace the tab set with this panel
        // (a rail click keeps the old single-panel behaviour; the picker adds tabs).
        if self.panel_hosts.contains(&id) == Some(PanelZone::Right) {
            self.close_panel_in(PanelZone::Right, &id, cx);
            return;
        }
        if self.panel_hosts.has_any(PanelZone::Right) {
            let existing = self.panel_hosts.ids(PanelZone::Right);
            for id in &existing {
                self.panel_hosts.remove(PanelZone::Right, id);
            }
            if let Some(m) = cx.try_global::<PanelPlacement>() {
                for id in &existing {
                    m.forget(id);
                }
            }
            self.mark_session_dirty(cx);
            self.tweak_global(true, cx, |l| l.right_panel = None);
        }
        self.tweak_global(true, cx, |l| {
            l.right_panel = if l.right_panel.as_ref().map(|p| p.as_str()) == Some(id.as_str()) {
                None
            } else {
                Some(store::PanelId::new(id.as_str()))
            };
        });
    }

    pub(super) fn toggle_overlay(&mut self, which: Overlay, cx: &mut Context<Self>) {
        self.drawer.open = if self.drawer.open == Some(which) {
            None
        } else {
            Some(which)
        };
        self.drawer.epoch += 1;
        self.chrome
            .titlebar
            .update(cx, |t, cx| t.close_main_menu(cx));
        self.refresh(cx);
    }

    pub(super) fn close_overlay(&mut self, cx: &mut Context<Self>) {
        if self.drawer.open.take().is_some() {
            self.refresh(cx);
        }
    }

    /// Ctrl+B / the chevron of the sidebar: icons only and back. Where the sidebar is not docked
    /// (S, XS) it opens the overlay / drawer instead.
    pub(crate) fn toggle_sidebar_collapsed(&mut self, cx: &mut Context<Self>) {
        if self.eff.breakpoint <= Breakpoint::S {
            if self.eff.sidebar != SidebarMode::Off {
                self.toggle_overlay(Overlay::Left, cx);
            }
            return;
        }
        if self.eff.layout.sidebar.side == SidebarSide::Hidden {
            return;
        }
        self.sidebar_collapsed = !self.sidebar_collapsed;
        self.apply_adapted(true, cx);
        self.mark_session_dirty(cx);
        self.refresh(cx);
    }

    /// Right panel id to render now: the open overlay's, the layout's, or the previous docked one
    /// while it animates out.
    pub(super) fn right_id(&self) -> Option<PanelId> {
        if self.drawer.open == Some(Overlay::Right) {
            return Some(self.drawer.right.clone());
        }
        self.eff
            .layout
            .right_panel
            .clone()
            .or_else(|| {
                self.anim
                    .transition
                    .as_ref()
                    .and_then(|t| t.from.right_panel.clone())
            })
            .map(|p| PanelId::new(p.as_str()))
    }

    // ------------------------------------------------------------------------------------
    // Panel selector (rail button, Ctrl+Shift+P, the palette)
    // ------------------------------------------------------------------------------------

    /// Creates the picker entity and the placement memory. Called once when the shell mounts its
    /// panels; the `Ctrl+Shift+P` chord itself is bound by `keybindings` (`panels.toggle`).
    pub(super) fn init_panels_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn zone_hosts_need_sync(&self, cx: &App) -> bool {
        self.panel_hosts
            .panels()
            .into_iter()
            .any(|(zone, _, ctx, view)| view.is_none() || ctx != self.panel_ctx_for(zone, cx))
    }

    /// Builds (or re-targets) every panel of the new zone hosts. Needs `&mut Window`, so it runs
    /// from `sync_window`, never from render. `true` when something changed.
    pub(super) fn ensure_zone_hosts(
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

    // ------------------------------------------------------------------------------------
    // Dragging
    // ------------------------------------------------------------------------------------

    /// Applies the ratios of the body [`ui_kit::Resizable`] split (Sidebar / centre / Right /
    /// right sidebar) back to the persisted px widths. `roles`: `0` sidebar, `1` centre, `2` right
    /// panel, `3` right sidebar.
    pub(super) fn apply_body_split(
        &mut self,
        ratios: &[f32],
        roles: &[u8],
        sidebar_left: bool,
        cx: &mut Context<Self>,
    ) {
        let m = Metrics::of(self.eff.layout.density).margin;
        let body_w = (self.host.width - Self::rail_w(&self.eff.layout)).max(1.0);
        let handles = GUTTER * roles.len().saturating_sub(1) as f32;
        let available = (body_w - handles).max(1.0);
        let collapsed = self.eff.layout.sidebar.width_px == COLLAPSED_SIDEBAR_W;
        let sb_min = f32::from(store::config::SIDEBAR_MIN_WIDTH);
        let sb_max = f32::from(store::config::SIDEBAR_MAX_WIDTH);
        for (ix, role) in roles.iter().enumerate() {
            let Some(&ratio) = ratios.get(ix) else {
                continue;
            };
            let px = ratio * available;
            match role {
                0 | 3 => {
                    // A collapsed sidebar keeps its icon-column width: no drag.
                    if collapsed || (*role == 0) != sidebar_left {
                        continue;
                    }
                    let w = (px - m).round().clamp(sb_min, sb_max) as u16;
                    if self.layout.sidebar.width_px != w {
                        self.tweak_global(false, cx, |l| l.sidebar.width_px = w);
                    }
                }
                2 => {
                    let w = (px - m).round().clamp(RIGHT_MIN_W, RIGHT_MAX_W);
                    if self.splits.right_w.is_none_or(|old| (old - w).abs() > 0.5) {
                        self.splits.right_w = Some(w);
                        self.mark_session_dirty(cx);
                        self.refresh(cx);
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn start_drag(&mut self, drag: Drag) {
        self.splits.drag = Some(drag);
        self.splits.drag_moved = false;
    }

    pub(super) fn on_mouse_move(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.splits.drag else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.end_drag(cx);
            return;
        }
        let b = self.splits.bounds.get();
        match drag {
            Drag::Sidebar {
                side,
                start_x,
                start_w,
            } => {
                let w = dragged_width(side, start_w, f32::from(e.position.x) - start_x);
                if self.layout.sidebar.width_px != w {
                    self.layout.sidebar.width_px = w;
                    self.eff.layout.sidebar.width_px = w;
                    self.splits.drag_moved = true;
                    self.refresh(cx);
                }
            }
            Drag::Right { start_x, start_w } => {
                let w = dragged_right_width(start_w, f32::from(e.position.x) - start_x);
                if self.splits.right_w != Some(w) {
                    self.splits.right_w = Some(w);
                    self.splits.drag_moved = true;
                    self.refresh(cx);
                }
            }
            Drag::DockRight { start_x, start_w } => {
                let total = f32::from(b.size.width) + self.dock.as_ref().map_or(0.0, |d| d.size);
                let w = dock::dragged_dock_size(
                    start_w,
                    f32::from(e.position.x) - start_x,
                    total,
                    dock::DockPlace::Right,
                );
                if let Some(d) = &mut self.dock
                    && d.size != w
                {
                    d.size = w;
                    self.splits.drag_moved = true;
                    self.refresh(cx);
                }
            }
            Drag::DockBottom { start_y, start_h } => {
                let total = f32::from(b.size.height) + self.dock.as_ref().map_or(0.0, |d| d.size);
                let h = dock::dragged_dock_size(
                    start_h,
                    f32::from(e.position.y) - start_y,
                    total,
                    dock::DockPlace::Bottom,
                );
                if let Some(d) = &mut self.dock
                    && d.size != h
                {
                    d.size = h;
                    self.splits.drag_moved = true;
                    self.refresh(cx);
                }
            }
            Drag::SplitX => {
                self.splits.ratio_x = crate::splits::ratio_at(
                    f32::from(e.position.x),
                    f32::from(b.origin.x),
                    f32::from(b.size.width),
                );
                self.splits.drag_moved = true;
                self.refresh(cx);
            }
            Drag::SplitY => {
                self.splits.ratio_y = crate::splits::ratio_at(
                    f32::from(e.position.y),
                    f32::from(b.origin.y),
                    f32::from(b.size.height),
                );
                self.splits.drag_moved = true;
                self.refresh(cx);
            }
        }
    }

    /// Releases a drag; a resized sidebar is persisted (debounced), and so is the session (right
    /// panel width, split ratios).
    pub(super) fn end_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.splits.drag.take() else {
            return;
        };
        if !std::mem::take(&mut self.splits.drag_moved) {
            return;
        }
        if let Drag::Sidebar { .. } = drag {
            let w = self.layout.sidebar.width_px;
            // A collapsed (S) sidebar is not resizable, so this is always the configured column.
            self.tweak_global(false, cx, |l| l.sidebar.width_px = w);
        }
        self.mark_session_dirty(cx);
    }

    // ------------------------------------------------------------------------------------
    // Process tracking without a job
    // ------------------------------------------------------------------------------------

    /// While tree-tracked owners exist (a shell Windows refused to put in a job, such as the
    /// Microsoft Store `pwsh`) **and** the procs panel is open and the window focused, refreshes
    /// them every `proc_svc::TREE_POLL_INTERVAL`. The task ends by itself as soon as one of those
    /// stops being true, so nothing ticks at rest. Called when the right panel or the window's
    /// focus changes, never from `render`.
    pub(super) fn sync_tree_poll(&mut self, cx: &mut Context<Self>) {
        if self.tasks.tree_poll.is_some()
            || !self.right_panel_active(&PanelId::new(ui_procs::PANEL_ID))
        {
            return;
        }
        let Some(services) = cx.try_global::<Services>().cloned() else {
            return;
        };
        let tracker = services.tracker.clone();
        if !tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .needs_polling()
        {
            return;
        }
        let Some(procs) = services.procs() else {
            return;
        };
        self.tasks.tree_poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(proc_svc::TREE_POLL_INTERVAL)
                    .await;
                let t = tracker.clone();
                let more = cx
                    .background_executor()
                    .spawn(async move { t.lock().unwrap_or_else(|p| p.into_inner()).poll_tree() })
                    .await;
                let wanted = this
                    .update(cx, |shell, cx| {
                        procs.update(cx, |_, cx| cx.notify());
                        shell.right_panel_active(&PanelId::new(ui_procs::PANEL_ID))
                            && notify::window_active()
                    })
                    .unwrap_or(false);
                if !more || !wanted {
                    break;
                }
            }
            this.update(cx, |shell, _| shell.tasks.tree_poll = None)
                .ok();
        }));
    }
}

/// Callback of the layout popover: hands the new layout to the shell.
fn apply_from_panel(shell: &WeakEntity<AppShell>, layout: LayoutConfig, cx: &mut App) {
    shell
        .update(cx, |s, cx| s.set_layout_config(layout, true, cx))
        .ok();
}

use gpui::WeakEntity;

// ---------------------------------------------------------------------------------------------
// The «Paneles» picker
// ---------------------------------------------------------------------------------------------

/// Number of panels from which the picker shows its search box.
const PICKER_SEARCH_FROM: usize = 9;

/// Width of the anchored picker card.
const PICKER_W: f32 = 300.0;
/// Gap between the trigger and the anchored card.
const PICKER_GAP: f32 = 6.0;

/// One registered panel as the picker lists it.
#[derive(Clone)]
struct PanelRow {
    id: PanelId,
    title: SharedString,
    icon: Icon,
    zones: &'static [PanelZone],
}

/// How the picker is presented: the centered modal ([`Dialog`]) the shortcut opens, or the
/// popover anchored to the button that opened it.
#[derive(Clone, Copy)]
enum PanelsMode {
    Centered,
    Anchored { bounds: Bounds<Pixels>, side: Side },
}

pub(crate) struct PanelsPanel {
    theme: Theme,
    open: bool,
    mode: PanelsMode,
    query: String,
    /// The row the keyboard is on (`Up`/`Down` move it, `Enter` opens it).
    highlight: usize,
    /// Where the focus was before an anchored open: closing returns it there.
    prev_focus: Option<FocusHandle>,
    focus: FocusHandle,
    search: Entity<TextField>,
    _search_sub: Option<Subscription>,
}

impl PanelsPanel {
    fn new(theme: Theme, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextField::new(theme, cx).placeholder("Buscar paneles…"));
        let mut this = Self {
            theme,
            open: false,
            mode: PanelsMode::Centered,
            query: String::new(),
            highlight: 0,
            prev_focus: None,
            focus: cx.focus_handle(),
            search,
            _search_sub: None,
        };
        this._search_sub = Some(cx.subscribe(
            &this.search,
            |this, field, event: &TextFieldEvent, cx| match event {
                TextFieldEvent::Changed => {
                    this.query = field.read(cx).text().to_string();
                    this.highlight = 0;
                    cx.notify();
                }
                // Enter/Esc are captured by the card (they need the window); this is the fallback
                // for a bare `TextFieldEvent::Submit` coming from somewhere else.
                TextFieldEvent::Submit => this.submit(cx),
                _ => {}
            },
        ));
        this
    }
}

impl PanelsPanel {
    fn registry_rows(cx: &App) -> Vec<PanelRow> {
        let mut rows: Vec<PanelRow> = cx
            .try_global::<PanelRegistry>()
            .map(|reg| {
                reg.all()
                    .map(|p| PanelRow {
                        id: p.id(),
                        title: p.title(),
                        icon: p.icon(),
                        zones: p.allowed_zones(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        rows.sort_by_key(|r| {
            let zone_ix = panel_target_zone(r.zones).map_or(4, zone_order);
            (zone_ix, r.title.to_lowercase())
        });
        rows
    }

    fn visible(&self, cx: &App) -> Vec<PanelRow> {
        let words: Vec<String> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        Self::registry_rows(cx)
            .into_iter()
            .filter(|r| {
                let hay = format!("{} {}", r.title.to_lowercase(), r.id.as_str()).to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .collect()
    }

    fn wants_search(&self, cx: &App) -> bool {
        Self::registry_rows(cx).len() >= PICKER_SEARCH_FROM
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// Clears the query and the keyboard row, and empties the search box.
    fn reset(&mut self, cx: &mut Context<Self>) {
        self.query.clear();
        self.highlight = 0;
        self.search.update(cx, |f, cx| f.set_text("", cx));
    }

    /// Shared bookkeeping of both presentations: remembers the previous focus, resets the query
    /// and gives the search box (or the card) the focus.
    fn begin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = true;
        self.prev_focus = window.focused(cx);
        self.reset(cx);
        self.focus_input(window, cx);
        cx.notify();
    }

    fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wants_search(cx) {
            self.search.read(cx).focus(window);
        } else {
            window.focus(&self.focus);
        }
    }

    /// `Ctrl+Shift+P` / the palette: a centered modal with a dimmed backdrop.
    pub(crate) fn open_centered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = PanelsMode::Centered;
        self.begin(window, cx);
        // The `Dialog` focuses its own surface when it first renders; bring the search box back
        // on the next frame so the user can type straight away.
        if self.wants_search(cx) {
            let search = self.search.clone();
            window.on_next_frame(move |window, cx| search.read(cx).focus(window));
        }
    }

    /// The titlebar / rail button: a popover anchored to `bounds` (flips and clamps so it never
    /// leaves the window).
    pub(crate) fn open_at(
        &mut self,
        bounds: Bounds<Pixels>,
        side: Side,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mode = PanelsMode::Anchored { bounds, side };
        self.begin(window, cx);
    }

    /// Closes without touching the focus (the toggle path; the centered `Dialog` restores it).
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.prev_focus = None;
        self.reset(cx);
        cx.notify();
    }

    /// Closes an anchored popover and returns the focus to where it was.
    pub(crate) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.reset(cx);
        if let PanelsMode::Anchored { .. } = self.mode
            && let Some(prev) = self.prev_focus.take()
        {
            window.focus(&prev);
        }
        cx.notify();
    }

    pub(crate) fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.query = query.to_string();
        self.highlight = 0;
        self.search.update(cx, |f, cx| f.set_text(query, cx));
        cx.notify();
    }

    pub(crate) fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.search.update(cx, |f, cx| f.set_theme(theme, cx));
        cx.notify();
    }

    fn choose(&mut self, id: PanelId, cx: &mut Context<Self>) {
        self.open = false;
        self.prev_focus = None;
        self.reset(cx);
        cx.emit(PanelsPanelEvent::Open(id));
        cx.notify();
    }

    /// The «Abrir en…» row: the panel goes to the exact zone the user clicked.
    fn choose_zone(&mut self, id: PanelId, zone: PanelZone, cx: &mut Context<Self>) {
        self.open = false;
        self.prev_focus = None;
        self.reset(cx);
        cx.emit(PanelsPanelEvent::OpenIn(id, zone));
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let rows = self.visible(cx);
        let row = rows
            .get(self.highlight)
            .or_else(|| rows.first())
            .map(|r| r.id.clone());
        if let Some(id) = row {
            self.choose(id, cx);
        }
    }

    /// Moves the keyboard row `delta` steps, wrapping.
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.visible(cx).len();
        if len == 0 {
            return;
        }
        self.highlight = (self.highlight as isize + delta).rem_euclid(len as isize) as usize;
        cx.notify();
    }

    /// The rows plus (when it fits) the search box. `with_header` adds the «Paneles» label used by
    /// the anchored card; the [`Dialog`] already has its own title.
    fn body(&self, me: &Entity<Self>, cx: &App, with_header: bool) -> Div {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let rows = self.visible(cx);
        let highlighted = rows
            .get(self.highlight)
            .or_else(|| rows.first())
            .map(|r| (r.id.clone(), r.zones));
        let mut list = ScrollArea::new("panels-picker-list", &theme).max_h(px(360.0));
        if rows.is_empty() {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child("Sin paneles"),
            );
        }
        let mut group: Option<PanelZone> = None;
        for (ix, row) in rows.into_iter().enumerate() {
            let zone = panel_target_zone(row.zones);
            if zone != group {
                group = zone;
                if let Some(z) = zone {
                    list = list.child(
                        div()
                            .px(px(8.0))
                            .pt(px(6.0))
                            .pb(px(2.0))
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child(panel_api::zone_label(z)),
                    );
                }
            }
            let pick = me.clone();
            let id = row.id.clone();
            let meta = zone.map(panel_api::zone_label).unwrap_or("");
            list = list.child(
                ListRow::new(
                    ElementId::Name(format!("picker-{}", row.id.as_str()).into()),
                    &theme,
                )
                .icon(row.icon)
                .title(row.title)
                .meta(meta)
                .selected(ix == self.highlight)
                .on_click(move |_, _, cx| {
                    pick.update(cx, |p, cx| p.choose(id.clone(), cx));
                }),
            );
        }
        let mut content = div().w_full().flex().flex_col().gap(px(4.0));
        if with_header {
            content = content.child(
                div()
                    .px(px(8.0))
                    .pt(px(4.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child("Paneles"),
            );
        }
        content = content.children(
            self.wants_search(cx)
                .then(|| div().px(px(2.0)).child(self.search.clone())),
        );
        content = content.child(list);
        if let Some((id, zones)) = highlighted {
            let mut zone_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .px(px(8.0))
                .pt(px(2.0))
                .flex_wrap()
                .child(
                    div()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child("Abrir en"),
                );
            for zone in zones {
                let pick = me.clone();
                let id = id.clone();
                let pill = Button::ghost(
                    format!("pick-zone-{}", zone_key(*zone)),
                    &theme,
                    panel_api::zone_label(*zone),
                )
                .on_click(move |_, _, cx| {
                    pick.update(cx, |p, cx| p.choose_zone(id.clone(), *zone, cx));
                });
                zone_row = zone_row.child(pill);
            }
            content = content.child(zone_row);
        }
        content
    }

    /// Wraps the content with the keyboard: `Up`/`Down`/`Enter` are captured even while the search
    /// box has the focus (they would otherwise move the text cursor). `Cancel` (Esc) closes an
    /// anchored popover with the window needed to restore the focus.
    fn keyed(&self, me: &Entity<Self>, cx: &mut Context<Self>, content: Div) -> Div {
        let content = content
            .capture_action({
                let m = me.clone();
                move |_: &tf_act::Down, _, cx| {
                    m.update(cx, |p, cx| p.step(1, cx));
                    cx.stop_propagation();
                }
            })
            .capture_action({
                let m = me.clone();
                move |_: &tf_act::Up, _, cx| {
                    m.update(cx, |p, cx| p.step(-1, cx));
                    cx.stop_propagation();
                }
            })
            .capture_action({
                let m = me.clone();
                move |_: &tf_act::Enter, _, cx| {
                    m.update(cx, |p, cx| p.submit(cx));
                    cx.stop_propagation();
                }
            });
        let content = content.capture_action({
            let m = me.clone();
            move |_: &tf_act::Cancel, window, cx| {
                m.update(cx, |p, cx| p.dismiss(window, cx));
                cx.stop_propagation();
            }
        });
        content.track_focus(&self.focus).on_key_down(cx.listener(
            |this, event: &gpui::KeyDownEvent, window, cx| match event.keystroke.key.as_str() {
                "escape" => this.dismiss(window, cx),
                "down" => this.step(1, cx),
                "up" => this.step(-1, cx),
                "enter" => this.submit(cx),
                _ => {}
            },
        ))
    }

    /// The centered modal: the library [`CommandPalette`] (its own fuzzy search, grouped rows,
    /// keyboard navigation, Esc and focus restoration). «Paneles» opens each panel in its
    /// preferred zone; the «Abrir en…» groups mount it in an exact zone.
    fn render_centered(&self, cx: &mut Context<Self>) -> AnyElement {
        let me = cx.entity();
        let rows = Self::registry_rows(cx);
        let mut default_items = Vec::with_capacity(rows.len());
        for row in &rows {
            let pick = me.clone();
            let id = row.id.clone();
            let zones = row
                .zones
                .iter()
                .map(|z| panel_api::zone_label(*z))
                .collect::<Vec<_>>()
                .join(" · ");
            default_items.push(
                CommandItem::new(
                    SharedString::from(format!("open:{}", row.id.as_str())),
                    row.title.clone(),
                )
                .icon(row.icon)
                .description(zones)
                .on_select(move |_, cx| {
                    pick.update(cx, |p, cx| p.choose(id.clone(), cx));
                }),
            );
        }
        let mut groups = vec![CommandGroup::new("Paneles", default_items)];
        for zone in [
            PanelZone::Sidebar,
            PanelZone::Main,
            PanelZone::Right,
            PanelZone::Bottom,
        ] {
            let mut items = Vec::new();
            for row in rows.iter().filter(|r| r.zones.contains(&zone)) {
                let pick = me.clone();
                let id = row.id.clone();
                items.push(
                    CommandItem::new(
                        SharedString::from(format!("open:{}:{}", row.id.as_str(), zone_key(zone))),
                        row.title.clone(),
                    )
                    .icon(row.icon)
                    .shortcut(panel_api::zone_label(zone))
                    .on_select(move |_, cx| {
                        pick.update(cx, |p, cx| p.choose_zone(id.clone(), zone, cx));
                    }),
                );
            }
            if !items.is_empty() {
                groups.push(CommandGroup::new(
                    SharedString::from(format!("Abrir en · {}", panel_api::zone_label(zone))),
                    items,
                ));
            }
        }
        let close = me;
        CommandPalette::new("panels-picker-palette", &self.theme)
            .open(self.open)
            .input(self.search.clone())
            .groups(groups)
            .placeholder("Buscar paneles…")
            .empty_label("Sin paneles")
            .on_dismiss(move |_window, cx| close.update(cx, |p, cx| p.close(cx)))
            .into_any_element()
    }

    /// The anchored popover: [`Positioned`] places the card next to the trigger and flips/clamps it
    /// inside the window. A transparent, occluding layer closes it on an outside click.
    fn render_anchored(
        &self,
        bounds: Bounds<Pixels>,
        side: Side,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.open {
            return div().into_any_element();
        }
        let me = cx.entity();
        let dismiss = me.clone();
        let content = self.body(&me, cx, true);
        let content = self.keyed(&me, cx, content);
        let card = Card::new(&self.theme)
            .w(px(PICKER_W))
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(content);
        let panel = Positioned::new(bounds)
            .preferred_side(side)
            .align(Align::Start)
            .offset(px(PICKER_GAP))
            .margin(px(8.0))
            .flip(true)
            .clamp(true)
            .child(
                div()
                    .debug_selector(|| "panels-picker-card".to_string())
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(card),
            );
        div()
            .id("panels-picker")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                dismiss.update(cx, |p, cx| p.dismiss(window, cx));
            })
            .child(panel)
            .into_any_element()
    }
}

impl EventEmitter<PanelsPanelEvent> for PanelsPanel {}

impl Render for PanelsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.mode {
            PanelsMode::Centered => self.render_centered(cx),
            PanelsMode::Anchored { bounds, side } => self.render_anchored(bounds, side, cx),
        }
    }
}

/// Anchor used by the screenshot demo when the titlebar button has not been measured yet: the
/// rail's third button (terminal, review, panels), from the rail constants.
fn demo_panels_anchor(_window: &Window) -> Bounds<Pixels> {
    let y = TITLEBAR_H + 4.0 + 2.0 * 40.0;
    Bounds::new(point(px(8.0), px(y)), size(px(36.0), px(36.0)))
}

#[cfg(test)]
mod layout_tests;
