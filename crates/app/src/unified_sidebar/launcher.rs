//! The «Lanzador» rows and the per-project launcher block. Moved out of `unified_sidebar.rs`.

use super::*;

/// A «Lanzador» row of a project: running dot, name and play / stop + restart.
fn launcher_row(
    p: &UnifiedProps,
    launcher: &Launcher,
    state: RunState,
    hover: Hsla,
) -> impl IntoElement + use<> {
    let t = p.theme;
    let c = t.colors;
    let ty = t.typography;
    let id = launcher.id;
    let dot = match state {
        RunState::Running => Some(c.accent),
        RunState::Idle => Some(c.outline),
        RunState::Stopped => None,
    };
    let glass = p.glass;
    let button = move |name: &str, ic: Icon, tip: &'static str| {
        IconButton::new(SharedString::from(format!("ulnc-{name}-{id}")), t, ic)
            .glass(glass)
            .size(20.0)
            .icon_size(11.0)
            .tooltip(tip)
    };
    let mut row = div()
        .id(SharedString::from(format!("ulnc-{id}")))
        .w_full()
        .h(px(24.0))
        .my(px(1.0))
        .pl(px(36.0))
        .pr(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(Radius::PILL))
        .hover(move |s| s.bg(hover))
        .child(
            div()
                .size(px(6.0))
                .flex_none()
                .rounded_full()
                .children(dot.map(|d| div().size_full().rounded_full().bg(d))),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_sm))
                .text_color(if state == RunState::Stopped {
                    c.muted
                } else {
                    c.text
                })
                .child(SharedString::from(launcher.name.clone())),
        );
    if state == RunState::Running {
        let restart = launcher.clone();
        row = row
            .child(
                button("restart", Icon::Update, "Reiniciar").on_click(move |_, _, cx| {
                    crate::launcher_host::run_action(LauncherAction::Restart(restart.clone()), cx)
                }),
            )
            .child(
                button("stop", Icon::Stop, "Detener (Ctrl+C)").on_click(move |_, _, cx| {
                    crate::launcher_host::run_action(LauncherAction::Stop(id), cx)
                }),
            );
    } else {
        let run = launcher.clone();
        let tip = if state == RunState::Idle {
            "Ejecutar de nuevo"
        } else {
            "Ejecutar en una pestaña nueva"
        };
        row = row.child(button("play", Icon::Play, tip).on_click(move |_, _, cx| {
            crate::launcher_host::run_action(LauncherAction::Run(run.clone()), cx)
        }));
    }
    row
}

/// The «Lanzador» list under a project: a foldable chip with the "+", its saved launchers and a
/// line for the suggestions that are not saved yet.
pub(super) fn launcher_block(
    p: &UnifiedProps,
    root: &Path,
    sec: &LauncherSection,
) -> gpui::AnyElement {
    let t = p.theme;
    let c = t.colors;
    let ty = t.typography;
    let folded = p.launchers_folded.contains(root);
    let hover = pill_bg(t, p.glass, false);
    let key = root.to_string_lossy().into_owned();
    let running = sec
        .rows
        .iter()
        .filter(|(_, s)| *s == RunState::Running)
        .count();
    let label = if running > 0 {
        format!("Lanzador · {running} en marcha")
    } else {
        "Lanzador".to_string()
    };
    let (view, root_fold, root_plus) = (p.view.clone(), root.to_path_buf(), root.to_path_buf());
    let chip = div()
        .id(SharedString::from(format!("ulnc-chip:{key}")))
        .occlude()
        .w_full()
        .h(px(24.0))
        .my(px(1.0))
        .pl(px(36.0))
        .pr(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(Radius::PILL))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_click(move |_, _, cx| {
            view.update(cx, |v, cx| v.toggle_launchers(&root_fold, cx));
        })
        .tab_stop_row(focus_bg(t, p.glass))
        .child(icon(
            if folded {
                Icon::ChevronRight
            } else {
                Icon::ChevronDown
            },
            12.0,
            c.muted,
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_xs))
                .text_color(if running > 0 { c.accent } else { c.muted })
                .child(SharedString::from(label)),
        )
        .child(
            IconButton::new(SharedString::from(format!("ulnc-add:{key}")), t, Icon::Plus)
                .glass(p.glass)
                .size(20.0)
                .icon_size(11.0)
                .tooltip("Nuevo lanzador en este proyecto")
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    crate::launcher_host::open_panel(root_plus.clone(), true, cx);
                }),
        );
    let mut block = div().flex().flex_col().child(chip);
    if !folded {
        for (l, state) in &sec.rows {
            block = block.child(launcher_row(p, l, *state, hover));
        }
        if sec.suggestions > 0 {
            let root_open = root.to_path_buf();
            block = block.child(
                div()
                    .id(SharedString::from(format!("ulnc-sug:{key}")))
                    .w_full()
                    .h(px(22.0))
                    .pl(px(52.0))
                    .pr(px(6.0))
                    .flex()
                    .items_center()
                    .rounded(px(Radius::PILL))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.outline)
                    .on_click(move |_, _, cx| {
                        crate::launcher_host::open_panel(root_open.clone(), false, cx)
                    })
                    .child(SharedString::from(if sec.suggestions == 1 {
                        "1 sugerencia".to_string()
                    } else {
                        format!("{} sugerencias", sec.suggestions)
                    })),
            );
        }
    }
    block.into_any_element()
}
