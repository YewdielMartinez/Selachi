//! GPUI tests for the Sidebar / Main / Bottom panel hosts (EX4-U). They use probe providers so the
//! assertions are about the host geometry (bounds, tabs, move, close, restore), not about any real
//! panel's contents.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyView, App, Context as GpuiContext, Entity, EventEmitter, FocusHandle, Render,
    TestAppContext, VisualTestContext, Window, div,
};
use panel_api::{
    CloseCheck, PanelCtx, PanelId, PanelProvider, PanelRegistry, PanelZone, TabEvent, TabHandle,
    TabIcon, TabModel, WidthClass,
};
use ui_kit::testing;

use super::*;

/// A tab without a process, so the shell has a main area to lay the hosts in.
struct Body {
    focus: FocusHandle,
}

impl Body {
    fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self {
            focus: cx.focus_handle(),
        })
    }
}

impl Render for Body {
    fn render(&mut self, _: &mut Window, _: &mut GpuiContext<Self>) -> impl IntoElement {
        div().size_full().track_focus(&self.focus)
    }
}

struct FakeTab {
    body: Entity<Body>,
}

impl EventEmitter<TabEvent> for FakeTab {}

impl TabModel for FakeTab {
    fn title(&self, _: &App) -> SharedString {
        "Prueba".into()
    }
    fn icon(&self, _: &App) -> TabIcon {
        TabIcon::Kind(ui_kit::Icon::Terminal)
    }
    fn content(&self, _: &App) -> AnyView {
        self.body.clone().into()
    }
    fn can_close(&self, _: &App) -> CloseCheck {
        CloseCheck::Allow
    }
    fn focus(&self, window: &mut Window, cx: &App) {
        self.body.read(cx).focus.focus(window);
    }
}

/// A view with a stable selector the tests can measure (`probe-view-<id>`).
struct ProbeView {
    id: &'static str,
    focus: FocusHandle,
}

impl Render for ProbeView {
    fn render(&mut self, _: &mut Window, _: &mut GpuiContext<Self>) -> impl IntoElement {
        div()
            .id(self.id)
            .debug_selector(|| format!("probe-view-{}", self.id))
            .size_full()
            .track_focus(&self.focus)
            .child(div().p(px(8.0)).child("probe"))
    }
}

struct ProbePanel {
    id: &'static str,
}

impl PanelProvider for ProbePanel {
    fn id(&self) -> PanelId {
        PanelId::new(self.id)
    }

    fn title(&self) -> SharedString {
        SharedString::from(self.id)
    }

    fn icon(&self) -> ui_kit::Icon {
        ui_kit::Icon::Layers
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[
            PanelZone::Sidebar,
            PanelZone::Main,
            PanelZone::Right,
            PanelZone::Bottom,
        ]
    }

    fn build(&self, _ctx: PanelCtx, _window: &mut Window, cx: &mut App) -> AnyView {
        cx.new(|cx| ProbeView {
            id: self.id,
            focus: cx.focus_handle(),
        })
        .into()
    }
}

/// A view that tells the test when it is dropped, so a close that leaks its entity shows up.
struct DropView {
    id: &'static str,
    focus: FocusHandle,
    drops: Rc<Cell<u32>>,
}

impl Drop for DropView {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

impl Render for DropView {
    fn render(&mut self, _: &mut Window, _: &mut GpuiContext<Self>) -> impl IntoElement {
        div()
            .id(self.id)
            .debug_selector(|| format!("probe-view-{}", self.id))
            .size_full()
            .track_focus(&self.focus)
            .child(div().p(px(8.0)).child("drop"))
    }
}

struct DropPanel {
    id: &'static str,
    drops: Rc<Cell<u32>>,
}

impl PanelProvider for DropPanel {
    fn id(&self) -> PanelId {
        PanelId::new(self.id)
    }

    fn title(&self) -> SharedString {
        SharedString::from(self.id)
    }

    fn icon(&self) -> ui_kit::Icon {
        ui_kit::Icon::Layers
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[PanelZone::Sidebar, PanelZone::Main, PanelZone::Bottom, PanelZone::Right]
    }

    fn build(&self, _ctx: PanelCtx, _window: &mut Window, cx: &mut App) -> AnyView {
        let drops = self.drops.clone();
        cx.new(move |cx| DropView {
            id: self.id,
            focus: cx.focus_handle(),
            drops,
        })
        .into()
    }
}

fn isolate_data_dir() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join(format!("selachi-host-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        // SAFETY: set once, before the first test builds a shell; it only redirects where the
        // stores of the test process live.
        unsafe {
            std::env::set_var(store::paths::DATA_DIR_ENV, &dir);
            std::env::set_var(store::paths::TEST_ENV, "1");
        }
    });
}

/// A shell in the «Orquestador» layout (sidebar docked) with three probe providers and one tab.
fn rig(cx: &mut TestAppContext) -> (Entity<AppShell>, &mut VisualTestContext) {
    rig_with(cx, |_| {})
}

/// [`rig`] plus extra providers, so a test can register a panel of its own.
fn rig_with(
    cx: &mut TestAppContext,
    extra: impl FnOnce(&mut PanelRegistry),
) -> (Entity<AppShell>, &mut VisualTestContext) {
    isolate_data_dir();
    cx.update(|cx| {
        crate::keybindings::bind_static(cx);
        crate::keybindings::install(cx, &Default::default());
        let mut registry = PanelRegistry::default();
        for id in ["probe-sidebar", "probe-a", "probe-b", "probe-c"] {
            registry.register(ProbePanel { id });
        }
        extra(&mut registry);
        cx.set_global(registry);
        let services = Services::new(cx);
        cx.set_global(services);
    });
    let mut config = Config::default();
    config
        .layout
        .select_preset(store::BuiltinPreset::Orquestador.into());
    // No zone transitions: the painted frame is the settled layout, so the bounds assertions are
    // about the fix, not about a mid-animation snapshot.
    config.layout.overrides.reduced_motion = Some(true);
    let boot = ConfigBoot {
        config: Arc::new(config),
        watcher: None,
        session: SessionBoot::default(),
        start_dir: None,
    };
    let (shell, vcx) = testing::open_window(cx, |window, cx| {
        let (shell, _) = AppShell::build(Theme::for_mode(Mode::Dark), boot, window, cx);
        shell
    });
    vcx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let body = Body::new(cx);
            let tab = cx.new(|_| FakeTab { body });
            let handle = TabHandle::new(tab);
            let id = handle.id();
            shell.push_tab(handle, Vec::new(), cx);
            shell.show_new_tab(id, window, cx);
        });
    });
    vcx.simulate_resize(gpui::size(gpui::px(1400.0), gpui::px(900.0)));
    vcx.run_until_parked();
    (shell, vcx)
}

fn open(shell: &Entity<AppShell>, vcx: &mut VisualTestContext, id: &str, zone: PanelZone) {
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.open_panel_in(PanelId::new(id), zone, window, cx)
        });
    });
    vcx.run_until_parked();
}

fn hosted_ids(
    shell: &Entity<AppShell>,
    vcx: &mut VisualTestContext,
    zone: PanelZone,
) -> Vec<String> {
    vcx.update(|_, cx| {
        shell
            .read(cx)
            .panel_hosts
            .ids(zone)
            .into_iter()
            .map(|i| i.as_str().to_string())
            .collect()
    })
}

fn probe_bounds(vcx: &mut VisualTestContext, id: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
    testing::bounds_of(vcx, &format!("probe-view-{id}"))
}

#[gpui::test]
fn a_panel_opens_with_real_bounds_in_each_new_zone(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    for (id, zone, host) in [
        ("probe-sidebar", PanelZone::Sidebar, "panel-host-sidebar"),
        ("probe-a", PanelZone::Main, "panel-host-main"),
        ("probe-b", PanelZone::Bottom, "panel-host-bottom"),
    ] {
        open(&shell, vcx, id, zone);
        assert_eq!(hosted_ids(&shell, vcx, zone), vec![id.to_string()], "{id}");
        assert!(
            testing::bounds_of(vcx, host).is_some(),
            "the {zone:?} host is painted"
        );
        let bounds = probe_bounds(vcx, id).unwrap_or_else(|| panic!("{id} is painted"));
        assert!(
            f32::from(bounds.size.width) > 1.0 && f32::from(bounds.size.height) > 1.0,
            "{id} has non-empty bounds: {bounds:?}"
        );
    }
}

#[gpui::test]
fn a_panel_can_move_between_zones_and_close(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    open(&shell, vcx, "probe-a", PanelZone::Sidebar);
    assert_eq!(hosted_ids(&shell, vcx, PanelZone::Sidebar), vec!["probe-a"]);

    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.move_panel(PanelId::new("probe-a"), PanelZone::Bottom, window, cx)
        });
    });
    vcx.run_until_parked();
    assert!(hosted_ids(&shell, vcx, PanelZone::Sidebar).is_empty());
    assert_eq!(hosted_ids(&shell, vcx, PanelZone::Bottom), vec!["probe-a"]);

    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.close_panel_in(PanelZone::Bottom, &PanelId::new("probe-a"), cx)
        });
    });
    vcx.run_until_parked();
    assert!(hosted_ids(&shell, vcx, PanelZone::Bottom).is_empty());
    assert!(
        testing::bounds_of(vcx, "panel-host-bottom").is_none(),
        "an empty host paints nothing (no empty gap)"
    );
}

#[gpui::test]
fn several_panels_in_one_zone_get_tabs(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    open(&shell, vcx, "probe-a", PanelZone::Bottom);
    open(&shell, vcx, "probe-b", PanelZone::Bottom);
    assert_eq!(
        hosted_ids(&shell, vcx, PanelZone::Bottom),
        vec!["probe-a", "probe-b"],
        "both panels share the host"
    );
    assert!(
        testing::bounds_of(vcx, "host-tabs-bottom").is_some(),
        "the host shows a tab strip for its panels"
    );
    // The second open made its panel the front one.
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.activate_hosted_panel(PanelZone::Bottom, &PanelId::new("probe-a"), window, cx)
        });
    });
    vcx.run_until_parked();
    assert!(probe_bounds(vcx, "probe-a").is_some());
    assert!(probe_bounds(vcx, "probe-b").is_none());
}

#[gpui::test]
fn a_tab_close_mark_removes_only_that_panel_and_frees_its_view(cx: &mut TestAppContext) {
    let drops = Rc::new(Cell::new(0u32));
    let counter = drops.clone();
    let (shell, vcx) = rig_with(cx, move |registry| {
        registry.register(DropPanel {
            id: "probe-drop",
            drops: counter,
        });
    });
    open(&shell, vcx, "probe-drop", PanelZone::Bottom);
    open(&shell, vcx, "probe-b", PanelZone::Bottom);
    assert_eq!(
        hosted_ids(&shell, vcx, PanelZone::Bottom),
        vec!["probe-drop", "probe-b"]
    );

    // The close mark of the panel that is not in front.
    let close = testing::bounds_of(vcx, "host-tab-bottom-close-probe-drop")
        .expect("the non-front tab has a close mark");
    testing::click_at(vcx, close.center());
    vcx.run_until_parked();

    assert_eq!(hosted_ids(&shell, vcx, PanelZone::Bottom), vec!["probe-b"]);
    let active = vcx.update(|_, cx| {
        shell
            .read(cx)
            .panel_hosts
            .active_id(PanelZone::Bottom)
            .map(|i| i.as_str().to_string())
    });
    assert_eq!(active.as_deref(), Some("probe-b"), "the front tab is unchanged");
    assert!(probe_bounds(vcx, "probe-b").is_some(), "the front panel stays");
    assert!(probe_bounds(vcx, "probe-drop").is_none());
    assert_eq!(drops.get(), 1, "the closed tab's view is released");
}

#[gpui::test]
fn a_middle_click_on_a_tab_closes_it(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    open(&shell, vcx, "probe-a", PanelZone::Bottom);
    open(&shell, vcx, "probe-b", PanelZone::Bottom);
    let tab = testing::bounds_of(vcx, "host-tab-bottom-probe-a")
        .expect("the sidebar tab is painted");
    let position = tab.center();
    vcx.simulate_event(gpui::MouseDownEvent {
        button: gpui::MouseButton::Middle,
        position,
        modifiers: gpui::Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    vcx.simulate_event(gpui::MouseUpEvent {
        button: gpui::MouseButton::Middle,
        position,
        modifiers: gpui::Modifiers::none(),
        click_count: 1,
    });
    vcx.run_until_parked();
    assert_eq!(hosted_ids(&shell, vcx, PanelZone::Bottom), vec!["probe-b"]);
}

#[gpui::test]
fn closing_a_tab_before_the_front_one_keeps_the_same_panel_in_front(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    open(&shell, vcx, "probe-a", PanelZone::Bottom);
    open(&shell, vcx, "probe-b", PanelZone::Bottom);
    open(&shell, vcx, "probe-c", PanelZone::Bottom);
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.activate_hosted_panel(PanelZone::Bottom, &PanelId::new("probe-b"), window, cx)
        });
    });
    vcx.run_until_parked();

    // Closing the first tab (before the front one) must not shift the front to `probe-c`.
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.close_panel_in(PanelZone::Bottom, &PanelId::new("probe-a"), cx)
        });
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert_eq!(
        hosted_ids(&shell, vcx, PanelZone::Bottom),
        vec!["probe-b", "probe-c"]
    );
    let active = vcx.update(|_, cx| {
        shell
            .read(cx)
            .panel_hosts
            .active_id(PanelZone::Bottom)
            .map(|i| i.as_str().to_string())
    });
    assert_eq!(active.as_deref(), Some("probe-b"), "the front tab is unchanged");
    assert!(
        probe_bounds(vcx, "probe-b").is_some(),
        "probe-b is still the front panel"
    );
    assert!(probe_bounds(vcx, "probe-a").is_none());
    assert!(probe_bounds(vcx, "probe-c").is_none());
}

#[gpui::test]
fn closing_a_panel_drops_its_view_entity(cx: &mut TestAppContext) {
    let drops = Rc::new(Cell::new(0u32));
    let counter = drops.clone();
    let (shell, vcx) = rig_with(cx, move |registry| {
        registry.register(DropPanel {
            id: "probe-drop",
            drops: counter,
        });
    });
    open(&shell, vcx, "probe-drop", PanelZone::Bottom);
    assert_eq!(hosted_ids(&shell, vcx, PanelZone::Bottom), vec!["probe-drop"]);
    assert_eq!(drops.get(), 0, "the open panel keeps its view alive");

    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.close_panel_in(PanelZone::Bottom, &PanelId::new("probe-drop"), cx)
        });
    });
    vcx.run_until_parked();

    assert!(hosted_ids(&shell, vcx, PanelZone::Bottom).is_empty());
    assert_eq!(drops.get(), 1, "closing the panel drops its view entity");
}

#[gpui::test]
fn a_restored_session_puts_panels_back_in_sidebar_bottom_and_main(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    let zones = BTreeMap::from([
        ("probe-sidebar".to_string(), "sidebar".to_string()),
        ("probe-a".to_string(), "bottom".to_string()),
        ("probe-b".to_string(), "main".to_string()),
    ]);
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.apply_panel_zones(&zones, cx);
            s.apply_panel_ratios(Some(0.3), Some(0.3), cx);
            s.restore_panel_hosts(window, cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        hosted_ids(&shell, vcx, PanelZone::Sidebar),
        vec!["probe-sidebar"]
    );
    assert_eq!(hosted_ids(&shell, vcx, PanelZone::Bottom), vec!["probe-a"]);
    assert_eq!(hosted_ids(&shell, vcx, PanelZone::Main), vec!["probe-b"]);
    for id in ["probe-sidebar", "probe-a", "probe-b"] {
        let bounds = probe_bounds(vcx, id).unwrap_or_else(|| panic!("{id} is painted again"));
        assert!(f32::from(bounds.size.width) > 1.0, "{id}: {bounds:?}");
    }
}

#[test]
fn host_ratios_stay_inside_their_bounds() {
    let hosts = PanelHosts::default();
    hosts.set_sidebar_ratio(0.01);
    hosts.set_bottom_ratio(0.99);
    assert_eq!(hosts.sidebar_ratio(), SIDEBAR_HOST_MIN);
    assert_eq!(hosts.bottom_ratio(), BOTTOM_HOST_MAX);
    assert_eq!(WidthClass::from_width(0.0), WidthClass::Compact);
}

#[gpui::test]
fn the_right_zone_hosts_several_panels_with_tabs(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    open(&shell, vcx, "probe-a", PanelZone::Right);
    open(&shell, vcx, "probe-b", PanelZone::Right);
    assert_eq!(
        hosted_ids(&shell, vcx, PanelZone::Right),
        vec!["probe-a", "probe-b"],
        "both right panels share the host"
    );
    assert!(
        testing::bounds_of(vcx, "host-tabs-right").is_some(),
        "the right host shows a tab strip"
    );
    assert!(
        probe_bounds(vcx, "probe-b").is_some(),
        "the last one is in front"
    );

    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.activate_hosted_panel(PanelZone::Right, &PanelId::new("probe-a"), window, cx)
        });
    });
    vcx.run_until_parked();
    assert!(probe_bounds(vcx, "probe-a").is_some());
    assert!(probe_bounds(vcx, "probe-b").is_none());

    // Closing the front panel leaves the other docked.
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.close_panel_in(PanelZone::Right, &PanelId::new("probe-a"), cx)
        });
    });
    vcx.run_until_parked();
    assert_eq!(hosted_ids(&shell, vcx, PanelZone::Right), vec!["probe-b"]);
    assert!(probe_bounds(vcx, "probe-b").is_some());
}

#[gpui::test]
fn the_panel_close_sits_left_of_the_window_controls_in_the_right_host(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    // A panel docked on the right (no right sidebar) puts the window controls at the far edge of
    // the right host: the panel's own close button must come before them, not after.
    open(&shell, vcx, "probe-a", PanelZone::Right);
    let panel_close = testing::bounds_of(vcx, "panel-close-right")
        .expect("the right host paints its panel close");
    let window_close =
        testing::bounds_of(vcx, "ctl-close").expect("the right host paints the window controls");
    assert!(
        panel_close.origin.x < window_close.origin.x,
        "the panel close ({panel_close:?}) sits left of the window close ({window_close:?})"
    );
}

#[gpui::test]
fn dragging_the_body_split_keeps_the_right_panel_painted(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    open(&shell, vcx, "probe-b", PanelZone::Right);
    vcx.run_until_parked();
    let handle = testing::bounds_of(vcx, "shell-body-split-handle-1")
        .or_else(|| testing::bounds_of(vcx, "shell-body-split-handle-0"))
        .expect("the body split has a handle");
    let start = handle.center();
    vcx.simulate_event(gpui::MouseDownEvent {
        button: gpui::MouseButton::Left,
        position: start,
        modifiers: gpui::Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    vcx.simulate_event(gpui::MouseMoveEvent {
        position: gpui::point(start.x - gpui::px(40.0), start.y),
        pressed_button: Some(gpui::MouseButton::Left),
        modifiers: gpui::Modifiers::none(),
    });
    vcx.run_until_parked();
    assert!(
        probe_bounds(vcx, "probe-b").is_some(),
        "the right panel keeps painting mid-drag"
    );
    assert!(
        testing::bounds_of(vcx, "panel-host-right").is_some(),
        "the right host keeps its bounds mid-drag"
    );
    vcx.simulate_event(gpui::MouseUpEvent {
        button: gpui::MouseButton::Left,
        position: gpui::point(start.x - gpui::px(40.0), start.y),
        modifiers: gpui::Modifiers::none(),
        click_count: 1,
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn the_layout_button_closes_the_popover_on_a_second_click(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    let bounds = testing::bounds_of(vcx, "tb-layout").expect("the layout button is painted");
    testing::click_at(vcx, bounds.center());
    vcx.run_until_parked();
    assert!(
        shell.read_with(vcx, |s, _| s.layout_panel.is_some()),
        "the first click opens the popover"
    );
    testing::click_at(vcx, bounds.center());
    vcx.run_until_parked();
    assert!(
        shell.read_with(vcx, |s, _| s.layout_panel.is_none()),
        "the second click closes it"
    );
}

#[gpui::test]
fn the_panels_button_toggles_the_picker_closed_on_a_second_click(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.init_panels_picker(window, cx)));
    vcx.run_until_parked();
    let button = testing::bounds_of(vcx, "tb-panels").expect("the Paneles button is on the bar");
    testing::click_at(vcx, button.center());
    vcx.run_until_parked();
    let picker = vcx.update(|_, cx| {
        cx.try_global::<PanelsUi>()
            .expect("the picker is mounted")
            .panel
            .clone()
    });
    assert!(
        picker.read_with(vcx, |p, _| p.is_open()),
        "the first click opens the picker"
    );
    testing::click_at(vcx, button.center());
    vcx.run_until_parked();
    assert!(
        !picker.read_with(vcx, |p, _| p.is_open()),
        "the second click closes it"
    );
}

#[gpui::test]
fn the_picker_anchors_to_the_paneles_button_even_with_more_panel_buttons(cx: &mut TestAppContext) {
    let (shell, vcx) = rig(cx);
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.init_panels_picker(window, cx);
            // Another panel button is painted to the right of «Paneles»: before the fix every
            // panel button wrote its own rect into the shared anchor cell, so the picker opened
            // anchored to the last one's place instead of this one.
            let mut layout = s.config.layout.clone();
            layout.overrides.titlebar = Some(store::TitlebarOverrides {
                panel_buttons: Some(vec![
                    store::PanelId::new("probe-a"),
                    store::PanelId::new("layout"),
                ]),
            });
            s.set_layout_config(layout, false, cx);
        });
    });
    vcx.run_until_parked();
    let panels = testing::bounds_of(vcx, "tb-panels").expect("the Paneles button is painted");
    let probe = testing::bounds_of(vcx, "tb-probe-a").expect("the probe-a button is painted");
    assert!(
        probe.origin.x > panels.origin.x,
        "probe-a is painted after Paneles"
    );
    testing::click_at(vcx, panels.center());
    vcx.run_until_parked();
    let picker = vcx.update(|_, cx| {
        cx.try_global::<PanelsUi>()
            .expect("the picker is mounted")
            .panel
            .clone()
    });
    match picker.read_with(vcx, |p, _| p.mode) {
        PanelsMode::Anchored { bounds, .. } => {
            assert!(
                (f32::from(bounds.origin.x) - f32::from(panels.origin.x)).abs() < 1.0
                    && (f32::from(bounds.origin.y) - f32::from(panels.origin.y)).abs() < 1.0,
                "the picker is anchored to the Paneles button ({bounds:?}), not the last one ({probe:?})"
            );
        }
        PanelsMode::Centered => panic!("the button must open the picker anchored, not centered"),
    }
}

#[gpui::test]
fn the_free_titlebar_drags_the_window_and_the_controls_do_not(cx: &mut TestAppContext) {
    let (_shell, vcx) = rig(cx);
    vcx.run_until_parked();
    let width = vcx.update(|window, _| f32::from(window.viewport_size().width));
    let area_at = |vcx: &mut VisualTestContext, x: f32, y: f32| {
        vcx.update(|window, _| window.window_control_area_at(gpui::point(gpui::px(x), gpui::px(y))))
    };
    // Every row of the bar, from its top pixel down, drags on its free space.
    for y in [1.0f32, 10.0, 20.0, 38.0] {
        let samples: Vec<_> = (0..)
            .map(|i| 2.0 + i as f32 * 10.0)
            .take_while(|x| *x < width)
            .map(|x| area_at(vcx, x, y))
            .collect();
        let drag = samples
            .iter()
            .filter(|a| **a == Some(gpui::WindowControlArea::Drag))
            .count();
        assert!(
            drag * 10 >= samples.len() * 7,
            "at y={y} only {drag} of {} points drag the window",
            samples.len()
        );
    }
    // The window buttons answer as themselves, not as a drag area.
    let close = testing::bounds_of(vcx, "ctl-close").expect("window controls");
    let c = close.center();
    assert_eq!(
        area_at(vcx, f32::from(c.x), f32::from(c.y)),
        Some(gpui::WindowControlArea::Close)
    );
}
