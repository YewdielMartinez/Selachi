//! Behavioural tests over a fake source: sampling gate, confirmation flow, layout switching.

use std::time::Duration;

use gpui::{AppContext as _, TestAppContext, VisualTestContext};
use panel_api::{PanelCtx, PanelZone, WidthClass};
use proc_svc::ProcState;
use theme::Theme;

use crate::model::OrphanSummary;
use crate::model::fixtures::{info, port, report, tracked};
use crate::plan::PlanKind;
use crate::state::testing::FakeSource;
use crate::state::{Dialog, ProcsModel, SAMPLE_INTERVAL, SummaryChanged};
use crate::view::ProcsPanel;

fn new_model(cx: &mut TestAppContext) -> (gpui::Entity<ProcsModel>, std::sync::Arc<FakeSource>) {
    let src = FakeSource::new();
    let model = cx.new(|_| ProcsModel::new(src.clone()));
    (model, src)
}

fn tick(cx: &mut TestAppContext, by: Duration) {
    cx.executor().advance_clock(by);
    cx.run_until_parked();
}

#[gpui::test]
async fn nothing_runs_while_hidden(cx: &mut TestAppContext) {
    let (_model, src) = new_model(cx);
    tick(cx, Duration::from_secs(60));
    assert_eq!(src.collects(), 0, "a hidden panel must not sample");
}

#[gpui::test]
async fn sampling_runs_every_two_seconds_only_while_visible(cx: &mut TestAppContext) {
    let (model, src) = new_model(cx);
    model.update(cx, |m, cx| m.set_visible(true, cx));
    cx.run_until_parked();
    assert_eq!(src.collects(), 1, "immediate sample on show");
    assert!(model.read_with(cx, |m, _| m.is_sampling()));
    tick(cx, SAMPLE_INTERVAL);
    assert_eq!(src.collects(), 2);
    tick(cx, SAMPLE_INTERVAL);
    assert_eq!(src.collects(), 3);

    model.update(cx, |m, cx| m.set_visible(false, cx));
    assert!(!model.read_with(cx, |m, _| m.is_sampling()));
    let after_hide = src.collects();
    tick(cx, Duration::from_secs(120));
    assert_eq!(src.collects(), after_hide, "no sampling after hiding");
    assert_eq!(
        src.resets.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "CPU baseline dropped"
    );

    model.update(cx, |m, cx| m.set_visible(true, cx));
    cx.run_until_parked();
    assert_eq!(
        src.collects(),
        after_hide + 1,
        "shows again with a fresh sample"
    );
}

#[gpui::test]
async fn last_view_dropping_stops_sampling(cx: &mut TestAppContext) {
    let (model, src) = new_model(cx);
    model.update(cx, |m, cx| {
        m.attach_view();
        m.attach_view();
        m.set_visible(true, cx);
    });
    cx.run_until_parked();
    model.update(cx, |m, cx| m.detach_view(cx));
    assert!(
        model.read_with(cx, |m, _| m.is_sampling()),
        "one view is still open"
    );
    model.update(cx, |m, cx| m.detach_view(cx));
    let n = src.collects();
    tick(cx, Duration::from_secs(30));
    assert_eq!(src.collects(), n);
}

#[gpui::test]
async fn job_events_refresh_even_when_hidden_but_are_throttled(cx: &mut TestAppContext) {
    let (model, src) = new_model(cx);
    model.update(cx, |m, cx| m.on_job_event(cx));
    cx.run_until_parked();
    assert_eq!(src.collects(), 1);
    // A burst of events inside the throttle window collapses into one trailing refresh.
    for _ in 0..20 {
        model.update(cx, |m, cx| m.on_job_event(cx));
    }
    cx.run_until_parked();
    assert_eq!(src.collects(), 1, "throttled");
    tick(cx, Duration::from_secs(3));
    assert_eq!(src.collects(), 2, "one trailing refresh");
    assert!(
        !model.read_with(cx, |m, _| m.is_sampling()),
        "events never start the loop"
    );
    assert_eq!(model.read_with(cx, |m, _| m.orphan_summary().count), 2);
}

#[gpui::test]
async fn summary_event_fires_when_orphans_change(cx: &mut TestAppContext) {
    let (model, _src) = new_model(cx);
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = seen.clone();
    let _sub = cx.update(|cx| {
        cx.subscribe(&model, move |_, ev: &SummaryChanged, _| {
            sink.borrow_mut().push(ev.0)
        })
    });
    model.update(cx, |m, cx| m.refresh(cx));
    cx.run_until_parked();
    let got = seen.borrow().clone();
    assert_eq!(
        got,
        [OrphanSummary {
            count: 2,
            ram_bytes: 435 * 1024 * 1024
        }]
    );
    model.update(cx, |m, cx| m.refresh(cx));
    cx.run_until_parked();
    assert_eq!(
        seen.borrow().len(),
        1,
        "unchanged summary is not re-announced"
    );
}

#[gpui::test]
async fn nothing_is_terminated_without_confirmation(cx: &mut TestAppContext) {
    let (model, src) = new_model(cx);
    model.update(cx, |m, cx| m.refresh(cx));
    cx.run_until_parked();

    // Confirming with no dialog does nothing.
    model.update(cx, |m, cx| m.confirm(cx));
    cx.run_until_parked();
    assert_eq!(src.terminations(), 0);

    // Requesting only builds a preview.
    model.update(cx, |m, cx| m.request_clean_orphans(cx));
    cx.run_until_parked();
    assert_eq!(src.terminations(), 0, "the preview must not terminate");
    let plan = model.read_with(cx, |m, _| match m.dialog() {
        Dialog::Confirm(p) => p.clone(),
        other => panic!("expected a confirmation, got {other:?}"),
    });
    assert_eq!(plan.kind, PlanKind::Orphans);
    assert_eq!(
        plan.items.iter().map(|i| i.pid).collect::<Vec<_>>(),
        [102, 103]
    );

    // Cancel discards it.
    model.update(cx, |m, cx| m.cancel(cx));
    model.update(cx, |m, cx| m.confirm(cx));
    cx.run_until_parked();
    assert_eq!(
        src.terminations(),
        0,
        "cancelled dialogs cannot be confirmed"
    );
    assert_eq!(model.read_with(cx, |m, _| m.dialog().clone()), Dialog::None);
}

#[gpui::test]
async fn confirm_terminates_exactly_the_previewed_roots(cx: &mut TestAppContext) {
    let (model, src) = new_model(cx);
    model.update(cx, |m, cx| m.request_clean_orphans(cx));
    cx.run_until_parked();
    model.update(cx, |m, cx| m.confirm(cx));
    cx.run_until_parked();
    assert_eq!(*src.terminated.lock().unwrap(), vec![vec![102]]);
    match model.read_with(cx, |m, _| m.dialog().clone()) {
        Dialog::Done { result, .. } => assert_eq!(result.stopped(), 1),
        other => panic!("expected Done, got {other:?}"),
    }
    // A second confirm after the run is inert.
    model.update(cx, |m, cx| m.confirm(cx));
    cx.run_until_parked();
    assert_eq!(src.terminations(), 1);
}

#[gpui::test]
async fn stop_one_process_previews_its_tree_and_respects_the_safety_layer(cx: &mut TestAppContext) {
    let (model, src) = new_model(cx);
    model.update(cx, |m, cx| m.request_stop(102, cx));
    cx.run_until_parked();
    let items = model.read_with(cx, |m, _| match m.dialog() {
        Dialog::Confirm(p) => p.items.iter().map(|i| i.pid).collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    });
    assert_eq!(items, [102, 103], "the process and its child");
    model.update(cx, |m, cx| m.cancel(cx));

    // A refused root (critical process) can be previewed but never confirmed.
    src.refuse.lock().unwrap().push(102);
    model.update(cx, |m, cx| m.request_stop(102, cx));
    cx.run_until_parked();
    model.update(cx, |m, cx| m.confirm(cx));
    cx.run_until_parked();
    assert_eq!(src.terminations(), 0);
    model.read_with(cx, |m, _| match m.dialog() {
        Dialog::Confirm(p) => assert!(p.is_empty() && p.refused.len() == 1),
        other => panic!("{other:?}"),
    });
}

#[gpui::test]
async fn a_vanished_process_gives_a_notice_not_a_kill(cx: &mut TestAppContext) {
    let (model, src) = new_model(cx);
    model.update(cx, |m, cx| m.request_stop(9_999, cx));
    cx.run_until_parked();
    assert!(model.read_with(cx, |m, _| matches!(m.dialog(), Dialog::Notice(_))));
    assert_eq!(src.terminations(), 0);
}

fn ctx(width: WidthClass) -> PanelCtx {
    PanelCtx::new(PanelZone::Right, width, Theme::dark())
}

/// The panel over a fake source in a real test window (fonts loaded, one frame painted).
fn open_panel(
    cx: &mut TestAppContext,
) -> (
    gpui::Entity<ProcsModel>,
    std::sync::Arc<FakeSource>,
    &mut VisualTestContext,
) {
    cx.update(|cx| {
        cx.text_system().add_fonts(theme::fonts::embedded()).ok();
    });
    let (model, src) = new_model(cx);
    let (_panel, vcx) = {
        let model = model.clone();
        ui_kit::testing::open_window(cx, move |_, cx| {
            ProcsPanel::new(ctx(WidthClass::Regular), model, cx)
        })
    };
    vcx.run_until_parked();
    (model, src, vcx)
}

#[gpui::test]
async fn the_buttons_gate_every_termination_behind_the_preview(cx: &mut TestAppContext) {
    use ui_kit::testing::click_id;
    let (model, src, vcx) = open_panel(cx);
    // Two orphans are in the fake tree: the header button is enabled and only opens a preview.
    click_id(vcx, "procs-clean");
    vcx.run_until_parked();
    assert!(
        model.read_with(vcx, |m, _| matches!(m.dialog(), Dialog::Confirm(_))),
        "the click opens the confirmation"
    );
    assert_eq!(
        src.terminations(),
        0,
        "clicking \"Limpiar huérfanos\" must not terminate anything"
    );

    // Cancel discards the plan; there is nothing left to confirm.
    click_id(vcx, "dlg-cancel");
    vcx.run_until_parked();
    assert_eq!(
        model.read_with(vcx, |m, _| m.dialog().clone()),
        Dialog::None
    );
    assert_eq!(src.terminations(), 0);

    // Preview again and confirm: exactly the previewed roots are stopped.
    click_id(vcx, "procs-clean");
    vcx.run_until_parked();
    click_id(vcx, "dlg-confirm");
    vcx.run_until_parked();
    assert_eq!(*src.terminated.lock().unwrap(), vec![vec![102]]);
    assert!(model.read_with(vcx, |m, _| matches!(m.dialog(), Dialog::Done { .. })));
}

#[gpui::test]
async fn a_refused_plan_has_a_disabled_confirm_button(cx: &mut TestAppContext) {
    use ui_kit::testing::click_id;
    let (model, src, vcx) = open_panel(cx);
    // The only root of the preview is refused by the safety layer: the plan is empty.
    src.refuse.lock().unwrap().push(102);
    model.update(vcx, |m, cx| m.request_stop(102, cx));
    vcx.run_until_parked();
    assert!(model.read_with(
        vcx,
        |m, _| matches!(m.dialog(), Dialog::Confirm(p) if p.is_empty())
    ));
    click_id(vcx, "dlg-confirm");
    vcx.run_until_parked();
    assert_eq!(
        src.terminations(),
        0,
        "a disabled confirm button does nothing when clicked"
    );
    assert!(
        model.read_with(vcx, |m, _| matches!(m.dialog(), Dialog::Confirm(_))),
        "the dialog stays open"
    );
}

#[gpui::test]
async fn compact_layout_switches_with_the_width_class_and_renders(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.text_system().add_fonts(theme::fonts::embedded()).ok();
    });
    let (model, src) = new_model(cx);
    let (panel, vcx): (_, &mut VisualTestContext) = {
        let model = model.clone();
        cx.add_window_view(move |_, cx| ProcsPanel::new(ctx(WidthClass::Regular), model, cx))
    };
    vcx.run_until_parked();
    assert!(!panel.read_with(vcx, |p, _| p.is_compact()));
    assert!(src.collects() >= 1, "painting the panel starts sampling");
    assert!(model.read_with(vcx, |m, _| m.is_sampling()));

    panel.update(vcx, |p, cx| p.retarget(ctx(WidthClass::Compact), cx));
    vcx.run_until_parked();
    assert!(panel.read_with(vcx, |p, _| p.is_compact()));

    // Both widths and both tabs paint without panicking, with a dialog open too.
    model.update(vcx, |m, cx| m.request_clean_orphans(cx));
    vcx.run_until_parked();
    panel.update(vcx, |p, cx| p.retarget(ctx(WidthClass::Regular), cx));
    vcx.run_until_parked();
}

#[test]
fn metrics_hide_cpu_and_uptime_when_compact() {
    use crate::view::metrics_text;
    let up = Some(Duration::from_secs(125));
    assert_eq!(
        metrics_text(340 * 1024 * 1024, Some(3.4), up, false),
        "340 MB · 3,4% · 2m"
    );
    assert_eq!(
        metrics_text(340 * 1024 * 1024, Some(3.4), up, true),
        "340 MB"
    );
    assert_eq!(metrics_text(0, None, None, false), "0 KB · — · —");
}

/// The sample plus the app itself, one `selachi-agent` run and a plain terminal tab with a dev
/// server, so every section of the tree is drawn.
fn all_sections(src: &FakeSource) {
    let mut c = src.data.lock().unwrap();
    c.app_pid = Some(50);
    c.procs
        .push(info(50, 1, "selachi.exe", "selachi", 9_000, 40));
    c.procs.push(info(
        51,
        50,
        "selachi-agent.exe",
        "selachi-agent run claude --permission read-only",
        9_100,
        20,
    ));
    c.procs.push(info(
        52,
        51,
        "node.exe",
        r"node C:\workpi
ode_modules\.bin	sc --watch --preserveWatchOutput --project tsconfig.app.json",
        9_200,
        120,
    ));
    let shell = info(600, 1, "pwsh.exe", "pwsh -NoLogo", 9_000, 60);
    let dev = info(
        601,
        600,
        "npm.exe",
        "npm run dev -- --host 0.0.0.0",
        9_400,
        45,
    );
    c.reports.push(report(
        3,
        None,
        "",
        vec![
            tracked(shell, vec![], ProcState::Active, true),
            tracked(dev, vec![port(601, 3000, true)], ProcState::Active, false),
        ],
    ));
}

/// The panel lays out at the three widths of the side dock with every section drawn: no text is a
/// column of letters or words, nothing leaves the panel, no word breaks, the layout settles.
#[gpui::test]
async fn the_panel_fits_240_330_and_480_px_in_every_section(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.text_system().add_fonts(theme::fonts::embedded()).ok();
    });
    let src = FakeSource::new();
    all_sections(&src);
    let model = cx.new(|_| ProcsModel::new(src.clone()));
    let (panel, vcx) = {
        let model = model.clone();
        ui_kit::testing::open_window(cx, move |_, cx| {
            ProcsPanel::new(ctx(WidthClass::Regular), model, cx)
        })
    };
    vcx.run_until_parked();
    model.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();

    let mut bad = Vec::new();
    let mut widths: Vec<(f32, f32)> = Vec::new();
    for width in [240.0_f32, 330.0, 480.0] {
        panel.update(vcx, |p, cx| {
            p.retarget(ctx(WidthClass::from_width(width)), cx)
        });
        vcx.run_until_parked();
        let frame = ui_kit::layout_audit::measure(vcx, width, 900.0);
        let at = |what: &str| format!("procs at {width}px: {what}");
        if !frame.settled {
            bad.push(at("the layout never settled"));
        }
        ui_kit::layout_audit::check_texts(&at, &frame.texts, true, &mut bad);
        ui_kit::layout_audit::audit_scene(&at, &frame, "procs-panel", &[], &mut bad);
        // The tabs keep their natural width once they sit beside the button (not squeezed to "Á…").
        let tabs = frame
            .boxes
            .iter()
            .rev()
            .find(|b| b.label == "procs-tabs")
            .map_or(0.0, |b| f32::from(b.bounds.size.width));
        widths.push((width, tabs));
    }
    let natural = widths.iter().find(|(w, _)| *w == 480.0).map(|(_, t)| *t);
    for (width, tabs) in &widths {
        let squeezed = natural.is_some_and(|n| *width >= 330.0 && (tabs - n).abs() > 1.0);
        if squeezed {
            bad.push(format!(
                "procs at {width}px: the tabs are {tabs}px wide, {}px at 480px (squeezed)",
                natural.unwrap_or_default()
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "{} layout problems:
{}",
        bad.len(),
        bad.join(
            "
"
        )
    );
}

/// The four section headers and the probable-attribution wording are painted, with every section
/// drawn at the widest width.
#[gpui::test]
async fn sections_are_drawn_with_their_headers(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.text_system().add_fonts(theme::fonts::embedded()).ok();
    });
    let src = FakeSource::new();
    all_sections(&src);
    let model = cx.new(|_| ProcsModel::new(src.clone()));
    let (_panel, vcx) = {
        let model = model.clone();
        ui_kit::testing::open_window(cx, move |_, cx| {
            ProcsPanel::new(ctx(WidthClass::Regular), model, cx)
        })
    };
    vcx.run_until_parked();
    model.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    let frame = ui_kit::layout_audit::measure(vcx, 480.0, 900.0);
    let painted: Vec<&str> = frame.texts.iter().map(|t| t.text.as_str()).collect();
    for header in [
        "Selachi",
        "Agentes y sus procesos",
        "Lanzados desde tus terminales",
        "Otros (atribución probable)",
    ] {
        assert!(
            painted.iter().any(|t| t.contains(header)),
            "section header `{header}` is not painted; got {painted:?}"
        );
    }
}

#[gpui::test]
async fn freeing_a_port_previews_and_terminates_only_after_confirmation(cx: &mut TestAppContext) {
    let (model, src) = new_model(cx);
    model.update(cx, |m, cx| m.request_free_port(5173, true, cx));
    cx.run_until_parked();
    model.read_with(cx, |m, _| match m.dialog() {
        Dialog::Confirm(p) => {
            assert_eq!(
                p.kind,
                PlanKind::Port {
                    port: 5173,
                    tcp: true
                }
            );
            assert_eq!(p.roots.iter().map(|r| r.pid).collect::<Vec<_>>(), [101]);
            assert_eq!(p.title(), "Liberar :5173 · 1 proceso");
        }
        other => panic!("{other:?}"),
    });
    assert_eq!(src.terminations(), 0, "the preview alone kills nothing");
    model.update(cx, |m, cx| m.cancel(cx));
    cx.run_until_parked();
    assert_eq!(src.terminations(), 0, "cancelled: still nothing killed");

    model.update(cx, |m, cx| m.request_free_port(5173, true, cx));
    cx.run_until_parked();
    model.update(cx, |m, cx| m.confirm(cx));
    cx.run_until_parked();
    assert_eq!(src.terminations(), 1, "only the confirmed plan runs");
}

#[gpui::test]
async fn freeing_a_free_port_gives_a_notice_not_a_kill(cx: &mut TestAppContext) {
    let (model, src) = new_model(cx);
    model.update(cx, |m, cx| m.request_free_port(6553, true, cx));
    cx.run_until_parked();
    model.read_with(cx, |m, _| match m.dialog() {
        Dialog::Notice(msg) => assert!(msg.contains("6553"), "{msg}"),
        other => panic!("{other:?}"),
    });
    assert_eq!(src.terminations(), 0);
}

#[gpui::test]
async fn a_process_not_started_by_selachi_is_flagged_in_its_preview(cx: &mut TestAppContext) {
    let (model, src, vcx) = open_panel(cx);
    // :8000 is held by the external python (heuristic attribution, no job of ours).
    model.update(vcx, |m, cx| m.request_free_port(8000, true, cx));
    vcx.run_until_parked();
    model.read_with(vcx, |m, _| match m.dialog() {
        Dialog::Confirm(p) => {
            assert!(!p.roots.is_empty());
            assert!(p.roots.iter().all(|r| r.owner.is_none()));
        }
        other => panic!("{other:?}"),
    });
    assert_eq!(src.terminations(), 0, "drawing the warning kills nothing");
}

#[gpui::test]
async fn a_palette_request_for_ports_is_taken_once(cx: &mut TestAppContext) {
    let (model, _src) = new_model(cx);
    model.update(cx, |m, cx| m.request_ports(cx));
    cx.run_until_parked();
    assert!(model.update(cx, |m, _| m.take_ports_request()));
    assert!(!model.update(cx, |m, _| m.take_ports_request()));
}

#[test]
fn ports_carry_the_selachi_project_of_their_process() {
    use crate::model::build_snapshot;
    use crate::model::fixtures::sample;
    let s = build_snapshot(&sample());
    let vite = s.ports.iter().find(|p| p.port == 5173).expect("vite port");
    assert_eq!(vite.project.as_ref().map(|p| p.name.as_str()), Some("api"));
    let zombie = s
        .ports
        .iter()
        .find(|p| p.port == 5000)
        .expect("dotnet port");
    assert_eq!(zombie.project, None, "outside any project");
}

/// Opens the panel over `all_sections` data with a fresh sample, at the widest width.
async fn open_full_panel(
    cx: &mut TestAppContext,
) -> (gpui::Entity<ProcsModel>, &mut VisualTestContext) {
    cx.update(|cx| {
        cx.text_system().add_fonts(theme::fonts::embedded()).ok();
    });
    let src = FakeSource::new();
    all_sections(&src);
    src.data.lock().unwrap().procs.push(info(
        601,
        600,
        "npm.exe",
        "npm run dev -- --host 0.0.0.0",
        9_400,
        45,
    ));
    let model = cx.new(|_| ProcsModel::new(src.clone()));
    let (_panel, vcx) = {
        let model = model.clone();
        ui_kit::testing::open_window(cx, move |_, cx| {
            ProcsPanel::new(ctx(WidthClass::Regular), model, cx)
        })
    };
    vcx.run_until_parked();
    model.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    (model, vcx)
}

fn right_click(vcx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    vcx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::none());
    vcx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::none());
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
}

/// Right click on a process row opens its menu; "Detener" asks for the preview (kills nothing).
#[gpui::test]
async fn a_process_row_opens_its_menu_with_right_click(cx: &mut TestAppContext) {
    let _motion = ui_kit::motion::testing::reduced_motion_override(true);
    let (model, vcx) = open_full_panel(cx).await;
    let row = ui_kit::testing::bounds_of(vcx, "ctx-row-601").expect("the npm row is painted");
    right_click(vcx, row.center());
    assert!(
        ui_kit::testing::bounds_of(vcx, "ctx-row-601-menu-copy-pid").is_some(),
        "the row menu is open"
    );
    ui_kit::testing::click_id(vcx, "ctx-row-601-menu-stop");
    vcx.run_until_parked();
    model.read_with(vcx, |m, _| {
        assert!(
            matches!(m.dialog(), Dialog::Confirm(_)),
            "stopping from the menu shows the preview first: {:?}",
            m.dialog()
        );
    });
}

/// A header opens a fold / unfold menu with right click.
#[gpui::test]
async fn a_section_header_menu_folds_it(cx: &mut TestAppContext) {
    let _motion = ui_kit::motion::testing::reduced_motion_override(true);
    let (_model, vcx) = open_full_panel(cx).await;
    assert!(ui_kit::testing::bounds_of(vcx, "ctx-row-601").is_some());
    let header = ui_kit::testing::bounds_of(vcx, "ctx-sec-terminals").expect("section header");
    right_click(vcx, header.center());
    assert!(
        ui_kit::testing::bounds_of(vcx, "ctx-sec-terminals-menu-fold").is_some(),
        "the header menu is open"
    );
    ui_kit::testing::click_id(vcx, "ctx-sec-terminals-menu-fold");
    vcx.run_until_parked();
    ui_kit::motion::testing::settle(vcx);
    let frame = ui_kit::layout_audit::measure(vcx, 480.0, 900.0);
    let painted: Vec<&str> = frame.texts.iter().map(|t| t.text.as_str()).collect();
    assert!(
        painted
            .iter()
            .any(|t| t.contains("Lanzados desde tus terminales")),
        "the header stays"
    );
    assert!(
        !painted.iter().any(|t| t.contains("npm run dev")),
        "the section is folded: {painted:?}"
    );
}

/// At rest the list of rows asks for no frames (the reflow is idle).
#[gpui::test]
async fn the_process_list_is_idle_at_rest(cx: &mut TestAppContext) {
    let _motion = ui_kit::motion::testing::reduced_motion_override(false);
    let _clock = ui_kit::motion::testing::freeze_clock();
    let (_model, vcx) = open_full_panel(cx).await;
    ui_kit::motion::testing::settle(vcx);
    ui_kit::motion::testing::assert_idle(vcx);
}

// ----- "Tareas" tab: problems, open / agent routes, restart on save ----------------------------

mod tasks_tab {
    use super::*;
    use crate::task_model::TaskEvent;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn events(
        cx: &mut TestAppContext,
        model: &gpui::Entity<ProcsModel>,
    ) -> (Rc<RefCell<Vec<TaskEvent>>>, gpui::Subscription) {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        let sub = cx.update(|cx| {
            cx.subscribe(model, move |_, ev: &TaskEvent, _| {
                sink.borrow_mut().push(ev.clone())
            })
        });
        (seen, sub)
    }

    #[gpui::test]
    async fn output_is_parsed_and_counted(cx: &mut TestAppContext) {
        let (model, _src) = new_model(cx);
        model.update(cx, |m, cx| {
            m.task_started("t", "cargo build", std::path::PathBuf::from("."), cx);
            m.task_output("t", "error[E0308]: mismatched types\n  --> src/x.rs:10:5\n", cx);
            m.task_output("t", "src/a.ts(1,2): error TS2322: bad\nwarning", cx);
            m.task_output("t", ": unused\n --> src/y.rs:3:1\n", cx);
        });
        let (errors, warnings, n) = model.read_with(cx, |m, _| {
            let t = m.selected_task().unwrap();
            (t.error_count(), t.warning_count(), t.problems().len())
        });
        assert_eq!((errors, warnings, n), (2, 1, 3));
    }

    #[gpui::test]
    async fn open_problem_emits_only_for_existing_files(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/x.rs"), "fn main() {}").unwrap();
        let (model, _src) = new_model(cx);
        let (seen, _sub) = events(cx, &model);
        model.update(cx, |m, cx| {
            m.task_started("t", "cargo build", dir.path().to_path_buf(), cx);
            m.task_output(
                "t",
                "error: a\n --> src/x.rs:10:5\nerror: b\n --> src/gone.rs:1:1\n",
                cx,
            );
        });
        let ok = model.update(cx, |m, cx| m.open_problem("t", 0, cx));
        let missing = model.update(cx, |m, cx| m.open_problem("t", 1, cx));
        assert!(ok && !missing);
        let got = seen.borrow().clone();
        assert_eq!(
            got,
            [
                TaskEvent::OpenFile {
                    path: dir.path().join("src/x.rs"),
                    line: Some(10),
                    col: Some(5)
                },
                TaskEvent::FileMissing {
                    file: "src/gone.rs".into()
                }
            ]
        );
    }

    #[gpui::test]
    async fn send_to_agent_carries_location_message_and_output(cx: &mut TestAppContext) {
        let (model, _src) = new_model(cx);
        let (seen, _sub) = events(cx, &model);
        model.update(cx, |m, cx| {
            m.task_started("t", "cargo build", std::path::PathBuf::from(r"C:\p"), cx);
            m.task_output("t", "error[E0308]: mismatched types\n --> src/x.rs:10:5\n   |\n", cx);
            m.send_problem_to_agent("t", 0, cx);
        });
        let got = seen.borrow().clone();
        let [TaskEvent::AskAgent { markdown, cwd }] = got.as_slice() else {
            panic!("expected one AskAgent, got {got:?}");
        };
        assert!(markdown.contains("src/x.rs:10:5"));
        assert!(markdown.contains("mismatched types"));
        assert!(markdown.contains("cargo build"));
        assert_eq!(cwd, &std::path::PathBuf::from(r"C:\p"));
    }

    #[gpui::test]
    async fn no_watcher_unless_the_toggle_is_on(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (model, _src) = new_model(cx);
        model.update(cx, |m, cx| {
            m.task_started("t", "dev", dir.path().to_path_buf(), cx)
        });
        assert!(!model.read_with(cx, |m, _| m.is_watching("t")), "off by default");
        model.update(cx, |m, cx| m.set_restart_on_save("t", true, cx));
        assert!(model.read_with(cx, |m, _| m.is_watching("t")));
        // A restart of the task keeps the toggle and the watcher.
        model.update(cx, |m, cx| {
            m.task_started("t", "dev", dir.path().to_path_buf(), cx)
        });
        assert!(model.read_with(cx, |m, _| m.is_watching("t")));
        model.update(cx, |m, cx| m.set_restart_on_save("t", false, cx));
        assert!(!model.read_with(cx, |m, _| m.is_watching("t")), "off drops it");
        model.update(cx, |m, cx| m.set_restart_on_save("t", true, cx));
        model.update(cx, |m, cx| m.task_closed("t", cx));
        assert!(!model.read_with(cx, |m, _| m.is_watching("t")), "closing drops it");
    }

    #[gpui::test]
    async fn a_missing_folder_turns_the_toggle_back_off(cx: &mut TestAppContext) {
        let (model, _src) = new_model(cx);
        model.update(cx, |m, cx| {
            m.task_started("t", "dev", std::path::PathBuf::from(r"Z:\no\such\dir"), cx);
            m.set_restart_on_save("t", true, cx);
        });
        assert!(!model.read_with(cx, |m, _| m.is_watching("t")));
        assert!(!model.read_with(cx, |m, _| m.selected_task().unwrap().restart_on_save));
    }

    #[gpui::test]
    async fn a_change_signal_asks_the_host_to_restart(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (model, _src) = new_model(cx);
        let (seen, _sub) = events(cx, &model);
        model.update(cx, |m, cx| {
            m.task_started("t", "dev", dir.path().to_path_buf(), cx);
            // Toggle off: a stray signal does nothing.
            m.on_restart_signal("t", cx);
        });
        assert!(seen.borrow().is_empty());
        model.update(cx, |m, cx| {
            m.set_restart_on_save("t", true, cx);
            m.on_restart_signal("t", cx);
        });
        assert_eq!(*seen.borrow(), [TaskEvent::Restart { key: "t".into() }]);
    }
}

/// The "Tareas" tab with a failing task: toggle, problems, "Mandar al agente" and the clickable
/// output lines are drawn, and the layout holds at the three dock widths.
#[gpui::test]
async fn the_tasks_tab_shows_problems_and_fits_the_dock_widths(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.text_system().add_fonts(theme::fonts::embedded()).ok();
    });
    let (model, _src) = new_model(cx);
    let (panel, vcx) = {
        let model = model.clone();
        ui_kit::testing::open_window(cx, move |_, cx| {
            ProcsPanel::new(ctx(WidthClass::Regular), model, cx)
        })
    };
    model.update(vcx, |m, cx| {
        m.task_started("t1", "cargo build", std::path::PathBuf::from("."), cx);
        m.task_output(
            "t1",
            "   Compiling x v0.1.0\nerror[E0308]: mismatched types\n  --> src/x.rs:10:5\nsrc/a.ts(1,2): error TS2322: bad type\n",
            cx,
        );
        m.task_finished("t1", Some(101), cx);
    });
    panel.update(vcx, |p, cx| p.select_tasks(cx));
    vcx.run_until_parked();

    let mut bad = Vec::new();
    for width in [240.0_f32, 330.0, 480.0] {
        panel.update(vcx, |p, cx| {
            p.retarget(ctx(WidthClass::from_width(width)), cx)
        });
        vcx.run_until_parked();
        let frame = ui_kit::layout_audit::measure(vcx, width, 900.0);
        let at = |what: &str| format!("procs tasks at {width}px: {what}");
        if !frame.settled {
            bad.push(at("the layout never settled"));
        }
        ui_kit::layout_audit::check_texts(&at, &frame.texts, true, &mut bad);
        ui_kit::layout_audit::audit_scene(&at, &frame, "procs-panel", &[], &mut bad);
        if width == 480.0 {
            let painted: Vec<&str> = frame.texts.iter().map(|t| t.text.as_str()).collect();
            for want in [
                "Reiniciar al guardar",
                "2 errores",
                "0 advertencias",
                "Mandar al agente",
                "src/x.rs:10:5",
            ] {
                if !painted.iter().any(|t| t.contains(want)) {
                    bad.push(format!("missing {want:?} in {painted:?}"));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    // Clicking a problem asks the model to open it (the file is not under "." so it is missing).
    assert!(ui_kit::testing::bounds_of(vcx, "problem-t1-0-agent").is_some());
}
