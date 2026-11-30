//! Buttons: `IconButton` (rail, titlebar), `GhostButton` (quiet text action) and `Button`
//! (primary / tonal / ghost, like the white pills in the references).

use gpui::{
    App, ClickEvent, Div, ElementId, IntoElement, RenderOnce, SharedString, Stateful, Window, div,
    prelude::*, px,
};
use theme::{Radius, Theme};

use crate::focus;

use crate::icon::{Icon, Rotation, icon, icon_rotated};
use crate::tooltip::Tooltip;

pub(crate) type ClickFn = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// Square icon button. Exactly one in a group is usually `active` (the current view):
/// `surface_3` pill with the icon in `text`. Hover is a lighter pill (`surface_2`) that keeps
/// the muted icon, so a hovered button can never be mistaken for the active one.
///
/// ```ignore
/// IconButton::new("rail-git", &theme, Icon::GitBranch)
///     .active(false)
///     .tooltip("Git")
///     .on_click(|_, _, _| {})
/// ```
#[derive(IntoElement)]
pub struct IconButton {
    id: SharedString,
    theme: Theme,
    icon: Icon,
    rotation: Rotation,
    size: f32,
    icon_size: f32,
    active: bool,
    emphasize_on_hover: bool,
    glass: bool,
    passthrough: bool,
    focusable: bool,
    tooltip: Option<SharedString>,
    on_click: Option<ClickFn>,
}

impl IconButton {
    pub fn new(id: impl Into<SharedString>, theme: &Theme, icon: Icon) -> Self {
        Self {
            id: id.into(),
            theme: *theme,
            icon,
            rotation: Rotation::None,
            size: 36.0,
            icon_size: 16.0,
            active: false,
            emphasize_on_hover: false,
            glass: false,
            passthrough: false,
            focusable: true,
            tooltip: None,
            on_click: None,
        }
    }

    /// Keyboard focus (tab stop + ring). On by default; `false` for decorative use. A button
    /// without `on_click` is never focusable.
    pub fn focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    /// Do not occlude the hitboxes behind: a hovered ancestor stays hovered while the pointer is
    /// over this button (use it for affordances that live inside a hover-driven row).
    pub fn passthrough(mut self, on: bool) -> Self {
        self.passthrough = on;
        self
    }

    /// The button sits on a glass surface: its pills are translucent white (8 % hover, 12 %
    /// active) instead of opaque surfaces.
    pub fn glass(mut self, glass: bool) -> Self {
        self.glass = glass;
        self
    }

    /// Turns the glyph clockwise (a chevron-up is `ChevronDown` + `Rotation::Deg180`; no new SVGs).
    pub fn rotate(mut self, rotation: Rotation) -> Self {
        self.rotation = rotation;
        self
    }

    /// Edge of the square hit area (default 36, radius 10).
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    /// Icon edge (default 16).
    pub fn icon_size(mut self, size: f32) -> Self {
        self.icon_size = size;
        self
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    /// Ghost-style variant used by "+": the icon brightens to `text` on hover and a press
    /// uses `surface_3`.
    pub fn emphasize_on_hover(mut self, on: bool) -> Self {
        self.emphasize_on_hover = on;
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for IconButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = self.theme.colors;
        let fg = if self.active { c.text } else { c.muted };
        let id = ElementId::from(self.id.clone());
        let emphasize = self.emphasize_on_hover;
        let text = c.text;
        let glyph = icon_rotated(self.icon, self.rotation, self.icon_size, fg);
        // The "+" brightens through a hover *group*. The group name must be unique per instance,
        // not the element id: the shell paints two zones during a layout transition, and a repeated
        // id would otherwise address the wrong hitbox. The keyed state's entity id is unique per
        // element-id path and lives exactly as long as the button is rendered.
        let group: Option<SharedString> = (emphasize && !self.active).then(|| {
            let uid = window
                .use_keyed_state(
                    ElementId::NamedChild(Box::new(id.clone()), "ib-group".into()),
                    cx,
                    |_, _| (),
                )
                .entity_id()
                .as_u64();
            SharedString::from(format!("icon-button-{uid}"))
        });
        let glyph = match group.clone() {
            Some(g) => glyph.group_hover(g, move |s| s.text_color(text)),
            None => glyph,
        };
        let theme = self.theme;
        let (bg_active, bg_hover, bg_press): (gpui::Hsla, gpui::Hsla, gpui::Hsla) = if self.glass {
            (
                crate::glass_selected(&theme),
                crate::glass_hover(&theme),
                crate::glass_selected(&theme),
            )
        } else {
            (c.surface_3.into(), c.surface_2.into(), c.surface_3.into())
        };
        let focus =
            (self.focusable && self.on_click.is_some()).then(|| focus::handle(window, cx, &id));
        let el = div()
            .id(id.clone())
            .when_some(group, |d, g| d.group(g))
            .when(!self.passthrough, |d| d.occlude())
            .size(px(self.size))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(Radius::PILL))
            .cursor_pointer()
            .when(self.active, |d| d.bg(bg_active))
            .when(!self.active && !emphasize, |d| {
                d.hover(move |s| s.bg(bg_hover))
                    .active(move |s| s.bg(bg_hover))
            })
            .when(!self.active && emphasize, |d| {
                d.hover(move |s| s.bg(bg_hover))
                    .active(move |s| s.bg(bg_press))
            })
            .child(glyph);
        let mut el = crate::layout_probe::mark(
            el,
            crate::layout_probe::BoxKind::Widget,
            self.id.to_string(),
            false,
        );
        if let Some(f) = self.on_click {
            el = el.on_click(move |e, w, cx| f(e, w, cx));
        }
        if let Some(t) = self.tooltip {
            el = el.tooltip(Tooltip::text(&self.theme, t));
        }
        focus::wire(el, focus, &id, Radius::PILL, c.accent)
    }
}

/// Quiet text action: no background until hover, 28 px high, radius 10.
///
/// ```ignore
/// GhostButton::new("clear", &theme, "Limpiar").icon(Icon::Close).on_click(|_, _, _| {})
/// ```
#[derive(IntoElement)]
pub struct GhostButton {
    inner: Button,
}

impl GhostButton {
    pub fn new(id: impl Into<SharedString>, theme: &Theme, label: impl Into<SharedString>) -> Self {
        let mut inner = Button::new(id, theme, label, ButtonKind::Ghost);
        inner.height = 28.0;
        inner.radius = Some(Radius::PILL);
        Self { inner }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.inner.icon = Some(icon);
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.inner.tooltip = Some(text.into());
        self
    }

    /// Keyboard focus (tab stop + ring); on by default.
    pub fn focusable(mut self, focusable: bool) -> Self {
        self.inner.focusable = focusable;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.inner.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for GhostButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.inner.render(window, cx)
    }
}

/// Visual weight of a [`Button`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// The one main action: `text` colored pill with `bg` colored label (white in dark, ink in
    /// light), like the references.
    Primary,
    /// Secondary action: `surface_3` pill, `text` label.
    Tonal,
    /// Tertiary action: no fill, `muted` label, `surface_2` on hover.
    Ghost,
}

/// Pill-shaped button.
///
/// ```ignore
/// Button::primary("save", &theme, "Guardar").on_click(|_, _, _| {})
/// Button::tonal("cancel", &theme, "Cancelar")
/// ```
#[derive(IntoElement)]
pub struct Button {
    id: SharedString,
    theme: Theme,
    label: SharedString,
    kind: ButtonKind,
    icon: Option<Icon>,
    height: f32,
    radius: Option<f32>,
    disabled: bool,
    focusable: bool,
    tooltip: Option<SharedString>,
    on_click: Option<ClickFn>,
}

impl Button {
    pub fn new(
        id: impl Into<SharedString>,
        theme: &Theme,
        label: impl Into<SharedString>,
        kind: ButtonKind,
    ) -> Self {
        Self {
            id: id.into(),
            theme: *theme,
            label: label.into(),
            kind,
            icon: None,
            height: 32.0,
            radius: None,
            disabled: false,
            focusable: true,
            tooltip: None,
            on_click: None,
        }
    }

    pub fn primary(
        id: impl Into<SharedString>,
        theme: &Theme,
        label: impl Into<SharedString>,
    ) -> Self {
        Self::new(id, theme, label, ButtonKind::Primary)
    }

    pub fn tonal(
        id: impl Into<SharedString>,
        theme: &Theme,
        label: impl Into<SharedString>,
    ) -> Self {
        Self::new(id, theme, label, ButtonKind::Tonal)
    }

    pub fn ghost(
        id: impl Into<SharedString>,
        theme: &Theme,
        label: impl Into<SharedString>,
    ) -> Self {
        Self::new(id, theme, label, ButtonKind::Ghost)
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Dimmed, inert and not focusable.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Keyboard focus (tab stop + ring); on by default. `false` for decorative use.
    pub fn focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = self.theme.colors;
        let ty = self.theme.typography;
        let (bg, fg) = match self.kind {
            ButtonKind::Primary => (Some(c.text), c.bg),
            ButtonKind::Tonal => (Some(c.surface_3), c.text),
            ButtonKind::Ghost => (None, c.muted),
        };
        let kind = self.kind;
        let enabled = !self.disabled;
        let id = ElementId::from(self.id.clone());
        let focus = (enabled && self.focusable && self.on_click.is_some())
            .then(|| focus::handle(window, cx, &id));
        let ring_radius = self.radius.unwrap_or(self.height / 2.0);
        let probe_label = self.label.clone();
        let base: Stateful<Div> = div().id(id.clone());
        let el = base
            .occlude()
            .h(px(self.height))
            .flex_none()
            .whitespace_nowrap()
            .px(px(14.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .when(self.radius.is_none(), |d| d.rounded_full())
            .when_some(self.radius, |d, r| d.rounded(px(r)))
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_md))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(fg)
            .when_some(bg, |d, bg| d.bg(bg))
            .when(self.disabled, |d| d.opacity(0.4))
            .when(enabled, |d| {
                d.cursor_pointer().hover(move |s| match kind {
                    ButtonKind::Primary => s.opacity(0.88),
                    ButtonKind::Tonal => s.bg(c.surface_4),
                    ButtonKind::Ghost => s.bg(c.surface_2).text_color(c.text),
                })
            })
            .when_some(self.icon, |d, i| d.child(icon(i, 16.0, fg)))
            .child(self.label);
        let mut el =
            crate::layout_probe::mark(el, crate::layout_probe::BoxKind::Widget, probe_label, false);
        if enabled && let Some(f) = self.on_click {
            el = el.on_click(move |e, w, cx| f(e, w, cx));
        }
        if let Some(t) = self.tooltip {
            el = el.tooltip(Tooltip::text(&self.theme, t));
        }
        focus::wire(el, focus, &id, ring_radius, c.accent)
    }
}
