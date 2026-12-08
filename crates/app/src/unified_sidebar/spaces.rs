//! Space headers, the "+" / empty state of the project list and the pinned footer.
//! Moved out of `unified_sidebar.rs`.

use super::*;
use crate::menus::{space_items, to_mk_items};
use crate::paths::same_path;
use crate::sidebar_view::OpenSpaceMenu;
use ui_kit::{Button, DitherMeter, EmptyState};

/// A space header. A project: its folder name, branch and dirty dot; a click selects it (it is
/// where new terminals and chats go: tinted with the accent, which the active tab's grey pill
/// never is), the chevron folds it, and on hover a "+" (new terminal / chat here) and a "..." (the
/// menu, also on right click and Shift+F10) appear over its right edge. A status / agent group
/// (no folder) just folds.
pub(super) fn space_header(p: &UnifiedProps, s: &Space, folded: bool) -> impl IntoElement + use<> {
    let t = p.theme;
    let c = t.colors;
    let ty = t.typography;
    let key = s.key();
    let root = s.root.clone();
    let open = s.is_open();
    let project = !root.as_os_str().is_empty();
    let selected = project && p.selected.is_some_and(|sel| same_path(sel, &root));
    let missing = s.missing;
    let hover = pill_bg(t, p.glass, false);
    let tint: Hsla = Hsla {
        a: 0.17,
        ..Hsla::from(c.accent)
    };
    let show_buttons = project && p.hovered_space.as_ref() == Some(&key);
    let (view, view_chev, view_plus, view_hover) = (
        p.view.clone(),
        p.view.clone(),
        p.view.clone(),
        p.view.clone(),
    );
    let menu = p.menus.get(format!("space-{}", key.to_string_lossy()));
    let key_handle = menu.handle().clone();
    let chevron = {
        let tone = if selected { c.accent } else { c.muted };
        let g = icon(Icon::ChevronRight, 12.0, tone);
        if open && !folded {
            g.with_transformation(Transformation::rotate(radians(std::f32::consts::FRAC_PI_2)))
        } else {
            g
        }
    };
    let dirty_dot = s.dirty.then(|| {
        div()
            .size(px(6.0))
            .flex_none()
            .rounded_full()
            .bg(gpui::rgb(t.terminal.ansi[3]))
    });
    // Ids and hover are keyed by the space (its project path), never by its position: spaces
    // fold, reorder and appear while the pointer is over the list.
    let key_str = key.to_string_lossy().into_owned();
    let hover_key = key.clone();
    let focus = focus_bg(t, p.glass);
    let name_color = if missing {
        c.outline
    } else if selected {
        c.accent
    } else if open || project {
        c.text
    } else {
        c.muted
    };
    let bounds = p.header_bounds.clone();
    let bounds_key = root.clone();
    let (root_click, root_menu) = (root.clone(), root.clone());
    let root_plus = root.clone();
    let click_key = key.clone();
    let chev_key = key;
    let header = div()
        .id(SharedString::from(format!("space:{key_str}")))
        .relative()
        .occlude()
        .w_full()
        .h(px(30.0))
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .rounded(px(Radius::CONTROL))
        .cursor_pointer()
        .when(selected, move |d| d.bg(tint))
        .when(!selected, move |d| d.hover(move |st| st.bg(hover)))
        .on_hover(move |hovered, _, cx| {
            view_hover.update(cx, |v, cx| v.set_space_hover(&hover_key, *hovered, cx))
        })
        .on_click(move |_, _, cx| {
            send(
                &view,
                cx,
                if project {
                    SidebarEvent::SelectSpace(root_click.clone())
                } else {
                    SidebarEvent::ToggleSpace(click_key.clone())
                },
            );
        })
        .tab_stop_row(focus)
        .key_context("SidebarSpace")
        .on_action(move |_: &OpenSpaceMenu, window, _| {
            if !project {
                return;
            }
            let b = bounds.borrow().get(&bounds_key).copied();
            if let Some(b) = b {
                key_handle.open_below(b, window);
            }
        })
        .debug_selector({
            let k = key_str.clone();
            move || format!("space-{k}")
        })
        // Where the header was painted: the keyboard menu opens right under it.
        .child({
            let bounds = p.header_bounds.clone();
            let k = root;
            canvas(
                move |b, _, _| {
                    if project {
                        bounds.borrow_mut().insert(k.clone(), b);
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
        })
        .child(if open {
            // The chevron folds; the rest of the header selects.
            div()
                .id(SharedString::from(format!("space-fold:{key_str}")))
                .debug_selector({
                    let k = key_str.clone();
                    move || format!("space-fold-{k}")
                })
                .occlude()
                .size(px(18.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(Radius::CHIP))
                .when(project, |d| d.hover(move |st| st.bg(hover)))
                .tooltip(ui_kit::Tooltip::text(
                    t,
                    if folded { "Desplegar" } else { "Plegar" },
                ))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    send(&view_chev, cx, SidebarEvent::ToggleSpace(chev_key.clone()));
                })
                .child(chevron)
                .into_any_element()
        } else {
            div().size(px(18.0)).flex_none().into_any_element()
        })
        .child(
            div()
                .min_w_0()
                .flex_1()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_md))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(name_color)
                .child(SharedString::from(s.name.clone())),
        )
        // How many tabs the project has (visible even while it is folded).
        .children((open && !show_buttons).then(|| {
            div()
                .flex_none()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.outline)
                .child(SharedString::from(s.tabs.len().to_string()))
        }))
        .children(missing.then(|| {
            div()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.outline)
                .whitespace_nowrap()
                .child("no encontrada")
        }))
        .children(s.branch.clone().filter(|_| !missing).map(|b| {
            div()
                .max_w(px(90.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(SharedString::from(b))
        }))
        .children(dirty_dot)
        .children(show_buttons.then(|| {
            let bg: Hsla = if p.glass {
                glass_selected(t)
            } else {
                c.surface_3.into()
            };
            div()
                .absolute()
                .right(px(4.0))
                .top_0()
                .h_full()
                .flex()
                .items_center()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(1.0))
                        .rounded(px(Radius::CHIP))
                        .bg(bg)
                        .when(!missing, |d| {
                            d.child(
                                IconButton::new(
                                    SharedString::from(format!("space-add:{key_str}")),
                                    t,
                                    Icon::Plus,
                                )
                                .glass(p.glass)
                                .passthrough(true)
                                .size(22.0)
                                .icon_size(12.0)
                                .tooltip("Nueva terminal o chat aquí")
                                .on_click(move |e, _, cx| {
                                    cx.stop_propagation();
                                    send(
                                        &view_plus,
                                        cx,
                                        SidebarEvent::SpaceMenu {
                                            root: root_plus.clone(),
                                            at: e.position(),
                                            full: false,
                                        },
                                    );
                                }),
                            )
                        })
                        .child(menu_button(
                            t,
                            p.glass,
                            format!("space-more:{key_str}"),
                            Icon::Dots,
                            "Más opciones del proyecto",
                            &menu,
                        )),
                )
        }));
    let items = if project {
        to_mk_items(
            &space_items(&root_menu, true, missing, !s.tabs.is_empty()),
            pick(p.view),
        )
    } else {
        Vec::new()
    };
    menu.wrap(format!("space-ctx:{key_str}"), t, items, header)
}

/// The "+" of the "Espacios" header: add a project (the menu opens under it).
pub(super) fn add_project_button(p: &UnifiedProps) -> impl IntoElement + use<> {
    let view = p.view.clone();
    IconButton::new("sb-add-project", p.theme, Icon::FolderPlus)
        .glass(p.glass)
        .size(22.0)
        .icon_size(12.0)
        .tooltip("Agregar proyecto")
        .on_click(move |e, _, cx| send(&view, cx, SidebarEvent::AddProjectMenu(e.position())))
}

/// No project was ever added or opened: a short explanation and the one thing to do about it.
pub(super) fn empty_projects(p: &UnifiedProps) -> impl IntoElement + use<> {
    let view = p.view.clone();
    div().id("sb-empty-projects").px(px(4.0)).child(
        EmptyState::new(p.theme, "Sin proyectos agregados")
            .icon(Icon::Folder)
            .icon_size(24.0)
            .body("Agrega una carpeta: las nuevas terminales y chats se abrirán dentro de ella.")
            .padding_y(12.0)
            .action(
                Button::tonal("sb-empty-add", p.theme, "Agregar proyecto")
                    .icon(Icon::Plus)
                    .on_click(move |e, _, cx| {
                        send(&view, cx, SidebarEvent::AddProjectMenu(e.position()))
                    }),
            ),
    )
}

pub(super) fn footer(p: &UnifiedProps) -> impl IntoElement + use<> {
    let t = p.theme;
    let c = t.colors;
    let ty = t.typography;
    let view = p.view.clone();
    let usage_view = p.view.clone();
    div()
        .flex_none()
        .h(px(44.0))
        .px(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .id("sb-usage")
                .occlude()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .cursor_pointer()
                .tab_stop_row(focus_bg(t, p.glass))
                .on_click(move |_, _, cx| {
                    send(&usage_view, cx, SidebarEvent::ToggleUsage);
                })
                .child(DitherMeter::new(t).segments(6).value(p.usage.fraction))
                .child(
                    div()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .whitespace_nowrap()
                        .child(SharedString::from(format!("Uso  {}", p.usage.label))),
                ),
        )
        .child(
            IconButton::new("sb-settings", t, Icon::Settings)
                .glass(p.glass)
                .size(30.0)
                .tooltip("Ajustes (Ctrl+,)")
                .on_click(move |_, _, cx| send(&view, cx, SidebarEvent::Settings)),
        )
}
