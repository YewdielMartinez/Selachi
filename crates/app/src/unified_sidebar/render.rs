//! The full sidebar body and the icon-only collapsed column. Moved out of `unified_sidebar.rs`.

use super::launcher::launcher_block;
use super::spaces::{add_project_button, empty_projects, footer, space_header};
use super::tabs::{kids_block, tab_row};
use super::*;
use std::time::Instant;
use ui_kit::SectionLabel;

/// The full sidebar body: scrolling middle plus the pinned footer.
pub fn unified_content(p: &UnifiedProps, panel_items: Vec<RailItem>) -> Stateful<Div> {
    let t = p.theme;
    let l = &p.layout.sidebar;
    let now = Instant::now();
    let mut body = div()
        .id("usb-body")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(8.0));
    if l.show_actions {
        let (a, b) = (p.view.clone(), p.view.clone());
        body = body.child(
            div()
                .flex()
                .flex_col()
                .child(action_row(
                    p,
                    "sb-act-new",
                    Icon::Plus,
                    "Nueva pestaña",
                    Some(p.dest.line()),
                    "Ctrl+N",
                    Box::new(move |_, _, cx| send(&a, cx, SidebarEvent::NewMenu)),
                ))
                .child(action_row(
                    p,
                    "sb-act-search",
                    Icon::Search,
                    "Buscar",
                    None,
                    "Ctrl+K",
                    Box::new(move |_, _, cx| send(&b, cx, SidebarEvent::Palette)),
                )),
        );
    }
    if l.panel_icons && !panel_items.is_empty() {
        body = body.child(panel_icons(p, panel_items));
    }
    let mut spaces = div().flex().flex_col().gap(px(4.0));
    spaces = spaces.child(
        div()
            .pl(px(10.0))
            .pr(px(2.0))
            .pt(px(2.0))
            .pb(px(2.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(SectionLabel::new(t, "Espacios").uppercase(true))
            .child(add_project_button(p)),
    );
    for s in &p.spaces {
        let folded = p.folded.contains(&s.key());
        let mut block = div().flex().flex_col();
        // Rows glide when a tab opens, closes or moves (reflow); nothing runs at rest.
        let rows_of = |nested: bool| {
            let rows: Vec<(SharedString, gpui::AnyElement)> = s
                .tabs
                .iter()
                .filter(|ti| !p.lineage.nested.contains(&p.tabs[**ti].id))
                .map(|&ti| {
                    let id = p.tabs[ti].id;
                    let row = div()
                        .flex()
                        .flex_col()
                        .child(tab_row(p, &p.tabs[ti], nested, now))
                        .children(kids_block(p, id))
                        .into_any_element();
                    (SharedString::from(format!("t{}", id.as_u64())), row)
                })
                .collect();
            ui_kit::motion::ReflowList::new(SharedString::from(format!(
                "sb-rows-{}",
                s.key().to_string_lossy()
            )))
            .items(rows)
        };
        if s.headless {
            spaces = spaces.child(block.child(rows_of(false)));
            continue;
        }
        block = block.child(space_header(p, s, folded));
        // V1: Dronte's link for this project («Base de datos: <alias> (Dronte)» or the env hint).
        if let Some(note) = p.dronte_notes.get(&s.root) {
            block = block.child(
                div()
                    .id(SharedString::from(format!(
                        "dronte-note-{}",
                        s.key().to_string_lossy()
                    )))
                    .w_full()
                    .min_w_0()
                    .pl(px(30.0))
                    .pr(px(8.0))
                    .pb(px(4.0))
                    .text_size(px(t.typography.ui_size_xs))
                    .text_color(t.colors.muted)
                    .whitespace_normal()
                    .child(note.clone()),
            );
        }
        if s.is_open() && !folded {
            block = block.child(rows_of(true));
        }
        if l.show_launchers
            && !(s.is_open() && folded)
            && !s.missing
            && let Some(sec) = p.launchers.get(&s.root)
        {
            block = block.child(launcher_block(p, &s.root, sec));
        }
        spaces = spaces.child(block);
    }
    if p.known_empty {
        spaces = spaces.child(empty_projects(p));
    }
    // A folder dropped anywhere on the list is added as a project.
    let view_drop = p.view.clone();
    spaces = spaces.relative().child(
        ui_kit::DropZone::new("spaces-drop", t, "Soltar para agregar como proyecto")
            .radius(10.0)
            .on_drop(move |paths, _, cx| {
                let paths = paths.to_vec();
                send(&view_drop, cx, SidebarEvent::DropOnSpace(paths));
            }),
    );
    body = body.child(spaces);
    let mut col = div().id("usb").size_full().flex().flex_col().child(body);
    if l.footer_usage {
        col = col.child(footer(p));
    }
    col
}

/// The icon-only column: expand, new tab, search, panel buttons, one icon per tab and settings.
pub fn unified_collapsed(p: &UnifiedProps, panel_items: Vec<RailItem>) -> Stateful<Div> {
    let t = p.theme;
    let l = &p.layout.sidebar;
    let view = p.view.clone();
    let mut col = div()
        .id("usb-collapsed")
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.0))
        .py(px(8.0));
    let mut top = div()
        .id("usb-collapsed-scroll")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.0));
    {
        let s = view.clone();
        top = top.child(
            IconButton::new("sb-expand", t, Icon::ChevronRight)
                .glass(p.glass)
                .tooltip("Expandir la barra lateral (Ctrl+B)")
                .on_click(move |_, _, cx| send(&s, cx, SidebarEvent::ToggleCollapsed)),
        );
    }
    if l.show_actions {
        let (a, b) = (view.clone(), view.clone());
        top = top
            .child(
                IconButton::new("sb-c-new", t, Icon::Plus)
                    .glass(p.glass)
                    .tooltip("Nueva pestaña (Ctrl+N)")
                    .on_click(move |_, _, cx| send(&a, cx, SidebarEvent::NewMenu)),
            )
            .child(
                IconButton::new("sb-c-search", t, Icon::Search)
                    .glass(p.glass)
                    .tooltip("Buscar (Ctrl+K)")
                    .on_click(move |_, _, cx| send(&b, cx, SidebarEvent::Palette)),
            );
        let c_view = view.clone();
        top = top.child(
            IconButton::new("sb-c-add-project", t, Icon::FolderPlus)
                .glass(p.glass)
                .tooltip("Agregar proyecto")
                .on_click(move |e, _, cx| {
                    send(&c_view, cx, SidebarEvent::AddProjectMenu(e.position()))
                }),
        );
    }
    if l.panel_icons {
        for item in panel_items {
            let RailItem {
                id,
                icon: ic,
                title,
                active,
                action,
            } = item;
            let mut b = IconButton::new(SharedString::from(format!("sbc-{id}")), t, ic)
                .glass(p.glass)
                .active(active)
                .tooltip(title);
            if let Some(a) = action {
                let v = view.clone();
                // The collapsed column is vertical: the picker grows to the right of the button.
                let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
                let read = bounds.clone();
                b = b.on_click(move |_, _, cx| {
                    let ev = match read.get() {
                        Some(anchor) => {
                            SidebarEvent::RailAt(a.clone(), anchor, ui_kit::Side::Right)
                        }
                        None => SidebarEvent::Rail(a.clone()),
                    };
                    send(&v, cx, ev);
                });
                let track = bounds;
                top = top.child(
                    div().relative().flex_none().child(b).child(
                        canvas(move |b, _, _| track.set(Some(b)), |_, (), _, _| {})
                            .absolute()
                            .size_full(),
                    ),
                );
            } else {
                top = top.child(b);
            }
        }
    }
    top = top.child(div().h(px(6.0)));
    for info in p.tabs {
        let id = info.id;
        let s = view.clone();
        let mut b = IconButton::new(
            SharedString::from(format!("sb-tab-{}", id.as_u64())),
            t,
            info.icon.icon(),
        )
        .glass(p.glass)
        .active(Some(id) == p.active)
        .tooltip(info.title.clone());
        b = b.on_click(move |_, _, cx| send(&s, cx, SidebarEvent::Select(id)));
        top = top.child(b);
    }
    col = col.child(top);
    if l.footer_usage {
        col = col.child(
            IconButton::new("sb-c-settings", t, Icon::Settings)
                .glass(p.glass)
                .tooltip("Ajustes (Ctrl+,)")
                .on_click(move |_, _, cx| send(&view, cx, SidebarEvent::Settings)),
        );
    }
    col
}
