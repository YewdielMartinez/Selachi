//! Custom 40 px titlebar pieces (DESIGN.md): breadcrumb, pill tabs, "+" and window controls.
//!
//! The shell composes them (see `app_shell`): the row is a native drag area
//! (`WindowControlArea::Drag`); every interactive child `occlude()`s it so its own clicks are not
//! swallowed by the caption hit test.

use gpui::{
    App, ClickEvent, Div, IntoElement, SharedString, Stateful, Window, WindowControlArea, div,
    prelude::*, px, rgb,
};
use panel_api::TabInfo;
use theme::{Radius, Theme};
use ui_kit::{Icon, IconButton, Pill, StatusGlyph, icon};

use crate::paths;
use crate::tab_state::TabFlags;

/// Height of the titlebar.
pub const TITLEBAR_H: f32 = 40.0;
const CTL_W: f32 = 46.0;
const TAB_PILL_H: f32 = 28.0;
const CLOSE_HOVER: u32 = 0xC42B1C;

fn control(theme: &Theme, id: &'static str, area: WindowControlArea, name: Icon) -> Stateful<Div> {
    let c = theme.colors;
    let close = area == WindowControlArea::Close;
    div()
        .id(id)
        .group(id)
        .occlude()
        .debug_selector(move || id.to_string())
        .window_control_area(area)
        .w(px(CTL_W))
        .h(px(TITLEBAR_H))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .hover(move |s| {
            if close {
                s.bg(rgb(CLOSE_HOVER))
            } else {
                s.bg(c.surface_2)
            }
        })
        .active(move |s| {
            if close {
                s.bg(rgb(CLOSE_HOVER))
            } else {
                s.bg(c.surface_3)
            }
        })
        .child(icon(name, 10.0, c.muted).group_hover(id, move |s| {
            if close {
                s.text_color(rgb(0xFFFFFF))
            } else {
                s.text_color(c.text)
            }
        }))
}

fn segment(theme: &Theme, text: impl Into<SharedString>, last: bool) -> Div {
    let c = theme.colors;
    let d = div()
        .whitespace_nowrap()
        .text_color(if last { c.text } else { c.muted });
    // Only the last segment (the path) may shrink and ellipsize.
    if last {
        d.min_w_0().overflow_hidden().text_ellipsis()
    } else {
        d.flex_none()
    }
    .child(text.into())
}

/// `last_only` (XS, S): just the last folder, without the `Selachi > Terminal` prefix.
pub fn breadcrumb(theme: &Theme, detail: SharedString, last_only: bool) -> impl IntoElement {
    let c = theme.colors;
    let sep = || icon(Icon::ChevronRight, 16.0, c.outline);
    if last_only {
        return div()
            .min_w_0()
            .max_w(px(220.0))
            .flex()
            .flex_row()
            .items_center()
            .child(segment(theme, detail, true));
    }
    div()
        .min_w_0()
        .max_w(px(420.0))
        .flex()
        .flex_row()
        .items_center()
        .child(segment(theme, "Selachi", false))
        .child(sep())
        .child(segment(theme, "Terminal", false))
        .child(sep())
        .child(segment(theme, detail, true))
}

/// Top pill of a tab: icon, title (italic while it is a preview), a status glyph while it has one,
/// and at the end a pin (pinned tabs: click to unpin) or a close mark on the active one.
/// `on_select` / `on_close` / `on_pin` get the tab's own handlers.
pub fn tab_pill(
    theme: &Theme,
    info: &TabInfo,
    active: bool,
    flags: TabFlags,
    on_select: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_pin: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let c = theme.colors;
    let id = info.id.as_u64();
    let title = paths::middle_truncate(&info.title, 24);
    let mut pill = Pill::new(format!("tab-{id}"), theme)
        .icon(info.icon.icon())
        .when_some(crate::agents::agent_of(&info.icon), |p, m| {
            p.brand(m.path())
        })
        .child(
            div()
                .whitespace_nowrap()
                .when(flags.preview, |d| d.italic())
                .child(SharedString::from(title)),
        )
        .active(active)
        .on_click(on_select)
        // With a title the user chose, the folder (and the automatic title) stay one hover away.
        .when_some(info.cwd.as_ref(), |p, cwd| {
            p.tooltip(SharedString::from(cwd.to_string_lossy().into_owned()))
        });
    if let Some(status) = info.status {
        pill = pill.child(StatusGlyph::new(theme, status));
    }
    if flags.pinned {
        pill = pill.child(
            div()
                .id(SharedString::from(format!("tab-pin-{id}")))
                .size(px(18.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(Radius::CHIP))
                .cursor_pointer()
                .hover(move |s| s.bg(c.surface_4))
                .tooltip(ui_kit::Tooltip::text(theme, "Desfijar"))
                .on_click(move |e, w, cx| {
                    cx.stop_propagation();
                    on_pin(e, w, cx);
                })
                .child(icon(Icon::Pin, 12.0, c.muted)),
        );
    } else if active {
        pill = pill.child(
            div()
                .id(SharedString::from(format!("tab-close-{id}")))
                .size(px(18.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(Radius::CHIP))
                .cursor_pointer()
                .hover(move |s| s.bg(c.surface_4))
                .on_click(move |e, w, cx| {
                    cx.stop_propagation();
                    on_close(e, w, cx);
                })
                .child(icon(Icon::Close, 10.0, c.muted)),
        );
    }
    pill
}

/// The header of a project's group in the tab strip: fold arrow, name and how many tabs it has.
/// `has_active`: the active tab is in it (it matters while the group is folded).
pub fn group_chip(
    theme: &Theme,
    key: &str,
    name: &str,
    count: usize,
    folded: bool,
    has_active: bool,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let c = theme.colors;
    let ty = theme.typography;
    let glyph = icon(Icon::ChevronRight, 10.0, c.muted);
    let glyph = if folded {
        glyph
    } else {
        glyph.with_transformation(gpui::Transformation::rotate(gpui::radians(
            std::f32::consts::FRAC_PI_2,
        )))
    };
    div()
        .id(SharedString::from(format!("tab-group-{key}")))
        .debug_selector({
            let k = key.to_string();
            move || format!("tab-group-{k}")
        })
        .occlude()
        .h(px(24.0))
        .flex_none()
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(Radius::CONTROL))
        .cursor_pointer()
        .bg(if has_active { c.surface_2 } else { c.surface_1 })
        .hover(move |s| s.bg(c.surface_3))
        .tooltip(ui_kit::Tooltip::text(
            theme,
            if folded {
                "Desplegar el grupo"
            } else {
                "Plegar el grupo"
            },
        ))
        .on_click(on_toggle)
        .child(glyph)
        .child(
            div()
                .max_w(px(140.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_sm))
                .text_color(if has_active { c.text } else { c.muted })
                .child(SharedString::from(name.to_string())),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.outline)
                .child(SharedString::from(count.to_string())),
        )
}

pub fn new_tab_button(
    theme: &Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    IconButton::new("tab-new", theme, Icon::Plus)
        .size(TAB_PILL_H)
        .emphasize_on_hover(true)
        .tooltip("Nueva pestaña (Ctrl+Shift+N)")
        .on_click(on_click)
}

/// The three window controls (minimize, maximize / restore, close), 138 x 40.
pub fn window_controls(theme: &Theme, maximized: bool) -> impl IntoElement + use<> {
    div()
        .flex_none()
        .flex()
        .flex_row()
        .child(control(
            theme,
            "ctl-min",
            WindowControlArea::Min,
            Icon::Minimize,
        ))
        .child(control(
            theme,
            "ctl-max",
            WindowControlArea::Max,
            if maximized {
                Icon::Restore
            } else {
                Icon::Maximize
            },
        ))
        .child(control(
            theme,
            "ctl-close",
            WindowControlArea::Close,
            Icon::Close,
        ))
}

/// An empty 40 px drag row with the shell's font; the caller adds the content.
pub fn title_row(theme: &Theme) -> Div {
    let ty = theme.typography;
    div()
        .h(px(TITLEBAR_H))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .window_control_area(WindowControlArea::Drag)
        .font_family(ty.ui_family)
        .text_size(px(ty.ui_size_md))
}
