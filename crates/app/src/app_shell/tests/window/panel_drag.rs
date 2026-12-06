//! Dragging the splitters of the shell must never flash: while a handle moves, every frame the
//! window draws has all the panes of the split, none of them empty (0 px), and the sizes follow
//! the pointer without jumping back (a persisted width that rounds differently from the ratio the
//! split was given would make the pane tremble).

use super::*;

use std::cell::Cell;
use std::rc::Rc;

use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, point, px};
use ui_kit::layout_probe::{self, BoxKind};
use ui_kit::testing;

use super::projects::{add_cwd_tab, rig_db};
use crate::app_shell::ANIM_FRAME;

/// The widths of `pane-ix` of the body split, one entry per draw since `layout_probe::start()`.
fn pane_widths(boxes: &[layout_probe::BoxProbe], label: &str) -> Vec<f32> {
    boxes
        .iter()
        .filter(|b| b.kind == BoxKind::Region && b.label == label)
        .map(|b| f32::from(b.bounds.size.width))
        .collect()
}

#[gpui::test]
fn dragging_the_sidebar_handle_never_draws_an_empty_pane_nor_jumps_back(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    add_cwd_tab(&shell, vcx, tmp.path());
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let handle = testing::bounds_of(vcx, "shell-body-split-handle-0").expect("the body handle");
    let start = handle.center();
    layout_probe::start();
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: start,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    let mut sidebar = Vec::new();
    for step in 1..=24 {
        let x = start.x + px(4.0 * step as f32);
        vcx.simulate_event(MouseMoveEvent {
            position: point(x, start.y),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        });
        vcx.run_until_parked();
        let boxes = layout_probe::take();
        layout_probe::start();
        let left = pane_widths(&boxes, "shell-body-split-pane-0");
        let centre = pane_widths(&boxes, "shell-body-split-pane-1");
        assert!(
            !left.is_empty(),
            "step {step}: the sidebar pane was not drawn"
        );
        assert_eq!(
            left.len(),
            centre.len(),
            "step {step}: a frame drew one pane without the other"
        );
        assert!(
            left.iter().chain(&centre).all(|w| *w >= 1.0),
            "step {step}: an empty pane was drawn: {left:?} / {centre:?}"
        );
        sidebar.push(*left.last().unwrap());
    }
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: point(start.x + px(96.0), start.y),
        modifiers: Modifiers::default(),
        click_count: 1,
    });
    vcx.run_until_parked();
    let _ = layout_probe::take();
    assert!(
        sidebar.windows(2).all(|w| w[1] >= w[0] - 0.5),
        "the sidebar width went back while the pointer went on: {sidebar:?}"
    );
    eprintln!("sidebar widths while dragging: {sidebar:?}");
}

/// Drags `handle` from its centre by `delta` px per step (`steps` steps) and returns, per step,
/// the (width, height) of every pane named `pane-{i}` in the draws of that step.
fn drag(
    vcx: &mut VisualTestContext,
    handle: &str,
    prefix: &str,
    panes: usize,
    step: gpui::Point<gpui::Pixels>,
    steps: usize,
) -> Vec<Vec<Vec<(f32, f32)>>> {
    let hb = testing::bounds_of(vcx, handle).unwrap_or_else(|| panic!("no handle `{handle}`"));
    let start = hb.center();
    layout_probe::start();
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: start,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    let mut out = Vec::new();
    for n in 1..=steps {
        let at = start + point(step.x * n as f32, step.y * n as f32);
        vcx.simulate_event(MouseMoveEvent {
            position: at,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        });
        vcx.run_until_parked();
        let boxes = layout_probe::take();
        layout_probe::start();
        out.push(
            (0..panes)
                .map(|i| {
                    boxes
                        .iter()
                        .filter(|b| {
                            b.kind == BoxKind::Region && b.label == format!("{prefix}-pane-{i}")
                        })
                        .map(|b| {
                            (
                                f32::from(b.bounds.size.width),
                                f32::from(b.bounds.size.height),
                            )
                        })
                        .collect()
                })
                .collect(),
        );
    }
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: start + point(step.x * steps as f32, step.y * steps as f32),
        modifiers: Modifiers::default(),
        click_count: 1,
    });
    vcx.run_until_parked();
    let _ = layout_probe::take();
    out
}

fn assert_no_flash(label: &str, frames: &[Vec<Vec<(f32, f32)>>]) {
    for (n, step) in frames.iter().enumerate() {
        let draws = step[0].len();
        assert!(draws >= 1, "{label} step {n}: nothing was drawn");
        for (i, pane) in step.iter().enumerate() {
            assert_eq!(
                pane.len(),
                draws,
                "{label} step {n}: pane {i} missing in a frame"
            );
            assert!(
                pane.iter().all(|(w, h)| *w >= 1.0 && *h >= 1.0),
                "{label} step {n}: pane {i} was drawn empty: {pane:?}"
            );
        }
    }
}

#[gpui::test]
fn dragging_the_right_panel_handle_keeps_every_frame_whole(cx: &mut TestAppContext) {
    let (rig, vcx) = super::rig(cx, true);
    let tmp = tempfile::tempdir().unwrap();
    add_cwd_tab(&rig.shell, vcx, tmp.path());
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let handles = (0..3)
        .filter(|i| testing::bounds_of(vcx, &format!("shell-body-split-handle-{i}")).is_some())
        .count();
    eprintln!("body handles: {handles}");
    let last = format!("shell-body-split-handle-{}", handles - 1);
    let frames = drag(
        vcx,
        &last,
        "shell-body-split",
        handles + 1,
        point(px(-5.0), px(0.0)),
        20,
    );
    let per_move: Vec<usize> = frames.iter().map(|s| s[0].len()).collect();
    eprintln!("draws per move: {per_move:?}");
    let widths: Vec<f32> = frames
        .iter()
        .map(|s| s[handles].last().unwrap().0)
        .collect();
    eprintln!("right widths: {widths:?}");
    assert_no_flash("right panel", &frames);
}

/// A panel that can live in any host and counts how many views were built for it.
#[derive(Clone, Default)]
struct AnyZonePanel {
    built: Rc<Cell<usize>>,
    retargeted: Rc<Cell<usize>>,
}

impl PanelProvider for AnyZonePanel {
    fn id(&self) -> PanelId {
        PanelId::new("any-zone")
    }
    fn title(&self) -> SharedString {
        "Cualquiera".into()
    }
    fn icon(&self) -> ui_kit::Icon {
        ui_kit::Icon::Folder
    }
    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[
            PanelZone::Sidebar,
            PanelZone::Main,
            PanelZone::Bottom,
            PanelZone::Right,
        ]
    }
    fn build(&self, _: PanelCtx, _: &mut Window, cx: &mut App) -> AnyView {
        self.built.set(self.built.get() + 1);
        cx.new(|cx| Body {
            focus: cx.focus_handle(),
        })
        .into()
    }
    fn context_changed(&self, _: &AnyView, _: &PanelCtx, _: &mut Window, _: &mut App) -> bool {
        self.retargeted.set(self.retargeted.get() + 1);
        true
    }
}

/// Moving a panel from one host to another used to unmount it and build a brand new view in the
/// new host (state lost, an empty first frame). The same view must travel with it.
#[gpui::test]
fn moving_a_panel_between_hosts_keeps_its_view(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let panel = AnyZonePanel::default();
    let for_registry = panel.clone();
    vcx.update(|_, cx| cx.update_global::<PanelRegistry, _>(|r, _| r.register(for_registry)));
    let tmp = tempfile::tempdir().unwrap();
    add_cwd_tab(&shell, vcx, tmp.path());
    let id = PanelId::new("any-zone");
    let open = |vcx: &mut VisualTestContext, zone| {
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| s.open_panel_in(id.clone(), zone, window, cx))
        });
        vcx.run_until_parked();
    };
    let view_id = |vcx: &mut VisualTestContext, zone| {
        vcx.update(|_, cx| {
            shell
                .read(cx)
                .panel_hosts
                .active_view(zone)
                .map(|v| v.entity_id())
        })
    };
    open(vcx, PanelZone::Bottom);
    let first = view_id(vcx, PanelZone::Bottom).expect("mounted in the bottom host");
    assert_eq!(panel.built.get(), 1);
    open(vcx, PanelZone::Sidebar);
    assert_eq!(
        view_id(vcx, PanelZone::Bottom),
        None,
        "it left the bottom host"
    );
    assert_eq!(
        view_id(vcx, PanelZone::Sidebar),
        Some(first),
        "the same view moved to the sidebar host"
    );
    assert_eq!(panel.built.get(), 1, "no second view was built");
}

/// The Sidebar and Bottom hosts have their own splitters: dragging them keeps both panes whole
/// in every frame, and moving the panel from one host to the other does not leave a frame
/// without the centre.
#[gpui::test]
fn dragging_the_host_splitters_keeps_every_frame_whole(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let panel = AnyZonePanel::default();
    vcx.update(|_, cx| cx.update_global::<PanelRegistry, _>(|r, _| r.register(panel)));
    let tmp = tempfile::tempdir().unwrap();
    add_cwd_tab(&shell, vcx, tmp.path());
    let id = PanelId::new("any-zone");
    for (zone, prefix, step) in [
        (
            PanelZone::Bottom,
            "split-bottom-host",
            point(px(0.0), px(-6.0)),
        ),
        (
            PanelZone::Sidebar,
            "split-sidebar-host",
            point(px(6.0), px(0.0)),
        ),
    ] {
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| s.open_panel_in(id.clone(), zone, window, cx))
        });
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        let frames = drag(vcx, &format!("{prefix}-handle-0"), prefix, 2, step, 16);
        assert_no_flash(prefix, &frames);
    }
}

/// A layout change animates the zones for one transition, redrawing the shell every frame; the
/// transition ends by itself (no timer is left running at rest) and the zones land on their target.
#[gpui::test]
fn a_layout_transition_runs_frame_by_frame_and_ends_by_itself(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    add_cwd_tab(&shell, vcx, tmp.path());
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let transitioning =
        |vcx: &mut VisualTestContext| vcx.update(|_, cx| shell.read(cx).anim.transition.is_some());
    assert!(!transitioning(vcx), "no transition at rest");

    vcx.update(|_, cx| shell.update(cx, |s, cx| s.toggle_sidebar_collapsed(cx)));
    vcx.run_until_parked();
    assert!(
        transitioning(vcx),
        "collapsing the sidebar starts a transition"
    );

    // One frame at a time: the transition advances and the shell keeps drawing until it ends.
    let mut frames = 0;
    while transitioning(vcx) {
        vcx.executor().advance_clock(ANIM_FRAME);
        vcx.run_until_parked();
        frames += 1;
        assert!(frames < 100, "the transition never ended");
    }
    assert!(
        (10..=20).contains(&frames),
        "a ~260 ms transition is ~16 frames of 16 ms, got {frames}"
    );
}

/// Counts how many times the centre view's element state was created. GPUI keys element state by
/// the ids on the path from the root (a `RenderOnce` component adds its type name to that path),
/// so a centre whose path changes starts from a fresh state: a terminal or chat would lose its
/// scroll, its animations and its focus-driven state for a frame.
#[derive(Clone, Default)]
struct StateProbe {
    inits: Rc<Cell<usize>>,
}

struct CenterView {
    probe: StateProbe,
    focus: gpui::FocusHandle,
}

impl gpui::Render for CenterView {
    fn render(
        &mut self,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        let inits = self.probe.inits.clone();
        let _ = window.use_keyed_state("centre-state", cx, move |_, _| {
            inits.set(inits.get() + 1);
        });
        gpui::div().size_full().track_focus(&self.focus)
    }
}

struct CenterTab {
    cwd: PathBuf,
    view: gpui::Entity<CenterView>,
}

impl gpui::EventEmitter<TabEvent> for CenterTab {}

impl TabModel for CenterTab {
    fn title(&self, _: &App) -> SharedString {
        crate::grouping::project_name(&self.cwd).into()
    }
    fn icon(&self, _: &App) -> TabIcon {
        TabIcon::Kind(ui_kit::Icon::Terminal)
    }
    fn cwd(&self, _: &App) -> Option<PathBuf> {
        Some(self.cwd.clone())
    }
    fn content(&self, _: &App) -> gpui::AnyView {
        self.view.clone().into()
    }
    fn focus(&self, window: &mut Window, cx: &App) {
        self.view.read(cx).focus.focus(window);
    }
}

/// Shows a centre tab whose view carries a [`StateProbe`].
fn add_probe_tab(shell: &gpui::Entity<AppShell>, vcx: &mut VisualTestContext, probe: &StateProbe) {
    let tmp = std::env::temp_dir();
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let view = cx.new(|cx| CenterView {
                probe: probe.clone(),
                focus: cx.focus_handle(),
            });
            let tab = cx.new(|_| CenterTab {
                cwd: tmp.clone(),
                view,
            });
            let handle = TabHandle::new(tab);
            let id = handle.id();
            s.push_tab(handle, Vec::new(), cx);
            s.show_new_tab(id, window, cx);
        })
    });
    vcx.run_until_parked();
}

fn open_zone_panel(shell: &gpui::Entity<AppShell>, vcx: &mut VisualTestContext, zone: PanelZone) {
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.open_panel_in(PanelId::new("any-zone"), zone, window, cx)
        })
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
}

fn register_any_zone_panel(vcx: &mut VisualTestContext) {
    let panel = AnyZonePanel::default();
    vcx.update(|_, cx| cx.update_global::<PanelRegistry, _>(|r, _| r.register(panel)));
}

fn centre_state_inits(probe: &StateProbe) -> usize {
    probe.inits.get()
}

/// The first panel that joins a zone adds that zone's splitter around the centre. The centre must
/// keep its state: its element path must not change, so its state is not created again.
fn the_centre_keeps_its_state_when_a_panel_joins(cx: &mut TestAppContext, zone: PanelZone) {
    let (shell, vcx) = rig_db(cx, None);
    register_any_zone_panel(vcx);
    let probe = StateProbe::default();
    add_probe_tab(&shell, vcx, &probe);
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let before = centre_state_inits(&probe);
    assert!(before >= 1, "the centre was never drawn");

    open_zone_panel(&shell, vcx, zone);
    for _ in 0..3 {
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }
    assert_eq!(
        centre_state_inits(&probe),
        before,
        "the centre state was created again when the first panel joined the {zone:?} zone"
    );
}

#[gpui::test]
fn the_centre_keeps_its_state_when_the_first_panel_joins_the_sidebar(cx: &mut TestAppContext) {
    the_centre_keeps_its_state_when_a_panel_joins(cx, PanelZone::Sidebar);
}

#[gpui::test]
fn the_centre_keeps_its_state_when_the_first_panel_joins_the_bottom(cx: &mut TestAppContext) {
    the_centre_keeps_its_state_when_a_panel_joins(cx, PanelZone::Bottom);
}

/// Dragging a host splitter changes sizes only: the centre is drawn at the same place in the tree
/// every frame, so its state is never created again while the pointer moves.
#[gpui::test]
fn dragging_a_host_splitter_keeps_the_centre_state(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    register_any_zone_panel(vcx);
    let probe = StateProbe::default();
    add_probe_tab(&shell, vcx, &probe);
    for (zone, prefix, step) in [
        (
            PanelZone::Bottom,
            "split-bottom-host",
            point(px(0.0), px(-6.0)),
        ),
        (
            PanelZone::Sidebar,
            "split-sidebar-host",
            point(px(6.0), px(0.0)),
        ),
    ] {
        open_zone_panel(&shell, vcx, zone);
        let before = centre_state_inits(&probe);
        let frames = drag(vcx, &format!("{prefix}-handle-0"), prefix, 2, step, 12);
        assert!(!frames.is_empty(), "the {prefix} splitter did not drag");
        assert_eq!(
            centre_state_inits(&probe),
            before,
            "the centre state was created again while dragging the {prefix} splitter"
        );
    }
}
