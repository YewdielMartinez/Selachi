//! Settings controls: `SegmentedControl`, `Toggle`, `Slider` and `SwatchRow`.
//!
//! All are stateless: the caller owns the value and re-renders from the `on_change` callback.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, Bounds, ElementId, Empty, IntoElement, Pixels, RenderOnce, Rgba, SharedString, Window,
    actions, canvas, div, prelude::*, px,
};
use theme::{Radius, Theme};

use crate::focus;
use crate::icon::{Icon, icon};

type IndexFn = Rc<dyn Fn(usize, &mut Window, &mut App) + 'static>;
type BoolFn = dyn Fn(bool, &mut Window, &mut App) + 'static;
type FloatFn = dyn Fn(f32, &mut Window, &mut App) + 'static;

// ---------------------------------------------------------------------------------------------
// SegmentedControl
// ---------------------------------------------------------------------------------------------

/// One option of a [`SegmentedControl`].
#[derive(Clone, Debug)]
pub struct Segment {
    pub label: SharedString,
    pub icon: Option<Icon>,
}

impl Segment {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            icon: None,
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
}

/// A row of mutually exclusive options on a tonal track (System / Dark / Light in Settings).
/// The selected segment is a `surface_3` pill; the others are muted text.
///
/// ```ignore
/// SegmentedControl::new("theme", &theme, ["Sistema", "Oscuro", "Claro"])
///     .selected(1)
///     .on_change(|ix, _, cx| { /* store ix */ })
/// ```
#[derive(IntoElement)]
pub struct SegmentedControl {
    id: SharedString,
    theme: Theme,
    segments: Vec<Segment>,
    selected: usize,
    track: Option<Rgba>,
    focusable: bool,
    compact: bool,
    on_change: Option<IndexFn>,
}

impl SegmentedControl {
    pub fn new<S: Into<Segment>>(
        id: impl Into<SharedString>,
        theme: &Theme,
        segments: impl IntoIterator<Item = S>,
    ) -> Self {
        Self {
            id: id.into(),
            theme: *theme,
            segments: segments.into_iter().map(Into::into).collect(),
            selected: 0,
            track: None,
            focusable: true,
            compact: false,
            on_change: None,
        }
    }

    /// Tighter segments (8 px of padding instead of 14): for a control that has to fit a narrow
    /// panel next to other things.
    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    /// Keyboard focus: every segment is a tab stop (`Enter` / `Space` select it) and shows the
    /// ring. On by default; `false` for decorative use.
    pub fn focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    pub fn selected(mut self, ix: usize) -> Self {
        self.selected = ix;
        self
    }

    /// Track color; defaults to `surface_1`. Use `surface_2` when the control sits on a
    /// `surface_1` card.
    pub fn track(mut self, track: Rgba) -> Self {
        self.track = Some(track);
        self
    }

    pub fn on_change(mut self, f: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl From<&str> for Segment {
    fn from(label: &str) -> Self {
        Segment::new(label.to_string())
    }
}

impl From<String> for Segment {
    fn from(label: String) -> Self {
        Segment::new(label)
    }
}

impl From<SharedString> for Segment {
    fn from(label: SharedString) -> Self {
        Segment::new(label)
    }
}

impl RenderOnce for SegmentedControl {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = self.theme.colors;
        let ty = self.theme.typography;
        let track = self.track.unwrap_or(c.surface_1);
        // On a `surface_2` track the pill must still read: step one tone up.
        let pill = if track == c.surface_2 {
            c.surface_4
        } else {
            c.surface_3
        };
        let on_change = self.on_change;
        let id = self.id;
        let focusable = self.focusable && on_change.is_some();
        let pad = if self.compact { 6.0 } else { 14.0 };
        let text_size = if self.compact {
            ty.ui_size_sm
        } else {
            ty.ui_size_md
        };
        let items: Vec<_> = self
            .segments
            .into_iter()
            .enumerate()
            .map(|(ix, seg)| {
                let selected = ix == self.selected;
                let fg = if selected { c.text } else { c.muted };
                let on_change = on_change.clone();
                let seg_id = ElementId::NamedInteger(id.clone(), ix as u64);
                let focus = focusable.then(|| focus::handle(window, cx, &seg_id));
                let el = div()
                    .id(seg_id.clone())
                    .occlude()
                    .h(px(28.0))
                    .px(px(pad))
                    // A segment is as wide as its label and the label never wraps; in a row that is
                    // too narrow the segments shrink together and cut their label with an ellipsis.
                    .flex_shrink()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .rounded(px(9.0))
                    .text_color(fg)
                    .cursor_pointer()
                    .when(selected, |d| d.bg(pill))
                    .when(!selected, |d| d.hover(move |s| s.text_color(c.text)))
                    .when_some(seg.icon, |d, i| d.child(icon(i, 16.0, fg)))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(seg.label),
                    )
                    .on_click(move |_, window, cx| {
                        if let Some(f) = &on_change {
                            f(ix, window, cx);
                        }
                    });
                focus::wire(el, focus, &seg_id, 9.0, c.accent)
            })
            .collect();
        let root = div()
            .flex()
            .flex_row()
            .flex_shrink()
            .min_w(px(0.0))
            .max_w_full()
            .items_center()
            .gap(px(2.0))
            .p(px(3.0))
            .rounded(px(Radius::SM))
            .bg(track)
            .font_family(ty.ui_family)
            .text_size(px(text_size))
            .children(items);
        crate::layout_probe::mark(
            root,
            crate::layout_probe::BoxKind::Widget,
            id.to_string(),
            false,
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Toggle
// ---------------------------------------------------------------------------------------------

/// On/off switch, 36 x 20. On = `accent_strong` track (an active state), off = `surface_3`.
///
/// ```ignore
/// Toggle::new("reduce-motion", &theme).on(true).on_change(|on, _, cx| { /* store */ })
/// ```
#[derive(IntoElement)]
pub struct Toggle {
    id: SharedString,
    theme: Theme,
    on: bool,
    focusable: bool,
    on_change: Option<Box<BoolFn>>,
}

impl Toggle {
    pub fn new(id: impl Into<SharedString>, theme: &Theme) -> Self {
        Self {
            id: id.into(),
            theme: *theme,
            on: false,
            focusable: true,
            on_change: None,
        }
    }

    /// Keyboard focus (tab stop + ring; `Space` / `Enter` flip it). On by default; a toggle
    /// without `on_change` is never focusable.
    pub fn focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }

    /// Called with the *new* value when clicked.
    pub fn on_change(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Box::new(f));
        self
    }
}

impl RenderOnce for Toggle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = self.theme.colors;
        let on = self.on;
        let id = ElementId::from(self.id.clone());
        let focus =
            (self.focusable && self.on_change.is_some()).then(|| focus::handle(window, cx, &id));
        let knob = if on {
            Rgba {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            }
        } else {
            c.outline
        };
        let mut el = div()
            .id(id.clone())
            .occlude()
            .w(px(36.0))
            .h(px(20.0))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .px(px(3.0))
            .rounded_full()
            .cursor_pointer()
            .bg(if on { c.accent_strong } else { c.surface_3 })
            .when(on, |d| d.justify_end())
            .child(div().size(px(14.0)).rounded_full().bg(knob));
        if let Some(f) = self.on_change {
            el = el.on_click(move |_, w, cx| f(!on, w, cx));
        }
        focus::wire(el, focus, &id, 10.0, c.accent)
    }
}

// ---------------------------------------------------------------------------------------------
// Slider
// ---------------------------------------------------------------------------------------------

actions!(
    ui_kit_slider,
    [
        /// One step down (`Left` / `Down`).
        SliderDecrease,
        /// One step up (`Right` / `Up`).
        SliderIncrease,
        /// A tenth of the range down (`PageDown`).
        SliderPageDown,
        /// A tenth of the range up (`PageUp`).
        SliderPageUp,
        /// The minimum (`Home`).
        SliderMin,
        /// The maximum (`End`).
        SliderMax,
    ]
);

/// Key context of a focused slider.
pub(crate) const SLIDER_CONTEXT: &str = "SelachiSlider";

pub(crate) fn bind_slider_keys(cx: &mut App) {
    use gpui::KeyBinding;
    cx.bind_keys([
        KeyBinding::new("left", SliderDecrease, Some(SLIDER_CONTEXT)),
        KeyBinding::new("down", SliderDecrease, Some(SLIDER_CONTEXT)),
        KeyBinding::new("right", SliderIncrease, Some(SLIDER_CONTEXT)),
        KeyBinding::new("up", SliderIncrease, Some(SLIDER_CONTEXT)),
        KeyBinding::new("pagedown", SliderPageDown, Some(SLIDER_CONTEXT)),
        KeyBinding::new("pageup", SliderPageUp, Some(SLIDER_CONTEXT)),
        KeyBinding::new("home", SliderMin, Some(SLIDER_CONTEXT)),
        KeyBinding::new("end", SliderMax, Some(SLIDER_CONTEXT)),
    ]);
}

/// A keyboard move of `delta` units (`step` when set, else 5 % of the range per unit), clamped to
/// the range and rounded to `step`. Pure, so it is unit tested.
pub(crate) fn slider_key_value(
    value: f32,
    min: f32,
    max: f32,
    step: Option<f32>,
    delta: f32,
) -> f32 {
    let unit = step.filter(|s| *s > 0.0).unwrap_or((max - min) * 0.05);
    let mut v = (value + delta * unit).clamp(min, max);
    if let Some(step) = step.filter(|s| *s > 0.0) {
        v = (min + ((v - min) / step).round() * step).clamp(min, max);
    }
    v
}

/// Payload of a slider drag; identifies which slider owns it.
struct SliderDrag(SharedString);

/// Horizontal slider with an optional "default" mark (a small tick on the track; the value
/// snaps to it when dragged close).
///
/// ```ignore
/// Slider::new("sidebar-alpha", &theme)
///     .range(0.0, 100.0)
///     .value(60.0)
///     .default_value(100.0)
///     .on_change(|v, _, cx| { /* store v */ })
/// ```
#[derive(IntoElement)]
pub struct Slider {
    id: SharedString,
    theme: Theme,
    min: f32,
    max: f32,
    value: f32,
    default: Option<f32>,
    step: Option<f32>,
    width: f32,
    focusable: bool,
    on_change: Option<Rc<FloatFn>>,
}

impl Slider {
    pub fn new(id: impl Into<SharedString>, theme: &Theme) -> Self {
        Self {
            id: id.into(),
            theme: *theme,
            min: 0.0,
            max: 1.0,
            value: 0.0,
            default: None,
            step: None,
            width: 200.0,
            focusable: true,
            on_change: None,
        }
    }

    /// Keyboard focus: tab stop, ring, and `Left` / `Right` (`Up` / `Down`), `PageUp` / `PageDown`,
    /// `Home` / `End`. On by default; a slider without `on_change` is never focusable.
    pub fn focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    pub fn range(mut self, min: f32, max: f32) -> Self {
        self.min = min;
        self.max = max.max(min + f32::EPSILON);
        self
    }

    pub fn value(mut self, value: f32) -> Self {
        self.value = value;
        self
    }

    /// Marks the factory default on the track.
    pub fn default_value(mut self, default: f32) -> Self {
        self.default = Some(default);
        self
    }

    /// Rounds emitted values to a multiple of `step`.
    pub fn step(mut self, step: f32) -> Self {
        self.step = Some(step);
        self
    }

    /// Track length in px (default 200).
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    pub fn on_change(mut self, f: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    fn fraction(&self, v: f32) -> f32 {
        ((v - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
    }
}

/// Maps a pointer x inside `[left, left + width]` to a value of the range, with step rounding
/// and snapping to the default mark. Pure, so it is unit tested.
pub(crate) fn slider_value(
    x: f32,
    left: f32,
    width: f32,
    min: f32,
    max: f32,
    step: Option<f32>,
    default: Option<f32>,
) -> f32 {
    let t = if width > 0.0 {
        ((x - left) / width).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mut v = min + t * (max - min);
    if let Some(step) = step.filter(|s| *s > 0.0) {
        v = (min + ((v - min) / step).round() * step).clamp(min, max);
    }
    if let Some(d) = default
        && (v - d).abs() <= (max - min) * 0.02
    {
        v = d;
    }
    v
}

struct DragGhost;

impl gpui::Render for DragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl RenderOnce for Slider {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        const KNOB: f32 = 14.0;
        const TRACK_H: f32 = 4.0;
        let c = self.theme.colors;
        let t = self.fraction(self.value);
        let default_t = self.default.map(|d| self.fraction(d));
        let (min, max, step, default, width) =
            (self.min, self.max, self.step, self.default, self.width);
        let id = self.id.clone();
        let drag_id = self.id.clone();
        let el_id = ElementId::from(self.id.clone());
        let focus =
            (self.focusable && self.on_change.is_some()).then(|| focus::handle(window, cx, &el_id));
        let on_change = self.on_change;
        let value = self.value;
        let key = {
            let on_change = on_change.clone();
            move |delta: f32, to: Option<f32>, window: &mut Window, cx: &mut App| {
                if let Some(f) = &on_change {
                    f(
                        to.unwrap_or_else(|| slider_key_value(value, min, max, step, delta)),
                        window,
                        cx,
                    );
                }
            }
        };
        let (k_dec, k_inc, k_pgd, k_pgu, k_min, k_max) = (
            key.clone(),
            key.clone(),
            key.clone(),
            key.clone(),
            key.clone(),
            key,
        );
        let set = {
            let on_change = on_change.clone();
            move |x: f32, left: f32, w: f32, window: &mut Window, cx: &mut App| {
                if let Some(f) = &on_change {
                    f(
                        slider_value(x, left, w, min, max, step, default),
                        window,
                        cx,
                    );
                }
            }
        };
        let set_move = set.clone();
        let set_down = set;
        // The element bounds are only known during paint; a canvas child records them for the
        // mouse-down handler (drag events carry their own bounds).
        let bounds_cell = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let down_bounds = bounds_cell.clone();
        let inner_w = width - KNOB; // the knob center travels `inner_w`

        let el = div()
            .id(el_id.clone())
            .key_context(SLIDER_CONTEXT)
            .on_action(move |_: &SliderDecrease, w, cx| k_dec(-1.0, None, w, cx))
            .on_action(move |_: &SliderIncrease, w, cx| k_inc(1.0, None, w, cx))
            .on_action(move |_: &SliderPageDown, w, cx| k_pgd(-10.0, None, w, cx))
            .on_action(move |_: &SliderPageUp, w, cx| k_pgu(10.0, None, w, cx))
            .on_action(move |_: &SliderMin, w, cx| k_min(0.0, Some(min), w, cx))
            .on_action(move |_: &SliderMax, w, cx| k_max(0.0, Some(max), w, cx))
            .occlude()
            .w(px(width))
            .h(px(20.0))
            .flex_none()
            .relative()
            .cursor_pointer()
            .child(
                canvas(move |b, _, _| bounds_cell.set(b), |_, (), _, _| {})
                    .absolute()
                    .size_full(),
            )
            // Track.
            .child(
                div()
                    .absolute()
                    .left(px(KNOB / 2.0))
                    .right(px(KNOB / 2.0))
                    .top(px((20.0 - TRACK_H) / 2.0))
                    .h(px(TRACK_H))
                    .rounded_full()
                    .bg(c.surface_3),
            )
            // Filled part (strong selection -> accent_strong).
            .child(
                div()
                    .absolute()
                    .left(px(KNOB / 2.0))
                    .top(px((20.0 - TRACK_H) / 2.0))
                    .h(px(TRACK_H))
                    .w(px(inner_w * t))
                    .rounded_full()
                    .bg(c.accent_strong),
            )
            // Default mark.
            .when_some(default_t, |d, dt| {
                d.child(
                    div()
                        .absolute()
                        .left(px(KNOB / 2.0 + inner_w * dt - 1.0))
                        .top(px(2.0))
                        .w(px(2.0))
                        .h(px(5.0))
                        .rounded(px(1.0))
                        .bg(c.outline),
                )
            })
            // Knob.
            .child(
                div()
                    .absolute()
                    .left(px(inner_w * t))
                    .top(px((20.0 - KNOB) / 2.0))
                    .size(px(KNOB))
                    .rounded_full()
                    .bg(c.text),
            )
            .on_mouse_down(gpui::MouseButton::Left, move |e, window, cx| {
                let b = down_bounds.get();
                set_down(
                    f32::from(e.position.x) - KNOB / 2.0,
                    f32::from(b.left()),
                    f32::from(b.size.width) - KNOB,
                    window,
                    cx,
                );
            })
            .on_drag(SliderDrag(drag_id), |_, _, _, cx| cx.new(|_| DragGhost))
            .on_drag_move::<SliderDrag>(move |ev, window, cx| {
                if ev.drag(cx).0 == id {
                    let b = ev.bounds;
                    set_move(
                        f32::from(ev.event.position.x) - KNOB / 2.0,
                        f32::from(b.left()),
                        f32::from(b.size.width) - KNOB,
                        window,
                        cx,
                    );
                }
            });
        focus::wire(el, focus, &el_id, 10.0, c.accent)
    }
}

// ---------------------------------------------------------------------------------------------
// SwatchRow
// ---------------------------------------------------------------------------------------------

/// A row of round color swatches (accent choices). The selected one gets a `text` colored ring.
///
/// ```ignore
/// SwatchRow::new("accent", &theme, [rgb(0x00AAFF), rgb(0x7FCB8F)])
///     .selected(Some(0))
///     .on_select(|ix, _, cx| { /* store ix */ })
/// ```
#[derive(IntoElement)]
pub struct SwatchRow {
    id: SharedString,
    theme: Theme,
    colors: Vec<Rgba>,
    selected: Option<usize>,
    focusable: bool,
    surface: Option<Rgba>,
    on_select: Option<IndexFn>,
}

/// Below this WCAG contrast ratio against its surface a swatch gets an `outline_soft` ring.
pub const SWATCH_RING_CONTRAST: f32 = 1.5;

fn channel_linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(c: Rgba) -> f32 {
    0.2126 * channel_linear(c.r) + 0.7152 * channel_linear(c.g) + 0.0722 * channel_linear(c.b)
}

/// WCAG contrast ratio of two colors (1.0 ..= 21.0).
pub fn contrast(a: Rgba, b: Rgba) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Does a swatch of `color` melt into `surfaces` (contrast under [`SWATCH_RING_CONTRAST`] with any of them)?
pub(crate) fn swatch_needs_ring(color: Rgba, surfaces: &[Rgba]) -> bool {
    surfaces
        .iter()
        .any(|s| contrast(color, *s) < SWATCH_RING_CONTRAST)
}

impl SwatchRow {
    pub fn new(
        id: impl Into<SharedString>,
        theme: &Theme,
        colors: impl IntoIterator<Item = Rgba>,
    ) -> Self {
        Self {
            id: id.into(),
            theme: *theme,
            colors: colors.into_iter().collect(),
            selected: None,
            focusable: true,
            surface: None,
            on_select: None,
        }
    }

    /// The surface the row sits on. A swatch whose contrast against it is under 1.5:1 (near-white
    /// on a light surface, near-black on a dark one) gets an `outline_soft` ring. Without it the
    /// check runs against `bg`, `surface_1` and `surface_2`, so it holds in every mode.
    pub fn surface(mut self, surface: Rgba) -> Self {
        self.surface = Some(surface);
        self
    }

    /// Keyboard focus: every swatch is a tab stop (`Enter` / `Space` pick it) and shows the ring.
    /// On by default.
    pub fn focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    pub fn selected(mut self, selected: Option<usize>) -> Self {
        self.selected = selected;
        self
    }

    pub fn on_select(mut self, f: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for SwatchRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = self.theme.colors;
        let id = self.id;
        let on_select = self.on_select;
        let selected = self.selected;
        let focusable = self.focusable && on_select.is_some();
        let surfaces: Vec<Rgba> = match self.surface {
            Some(s) => vec![s],
            None => vec![c.bg, c.surface_1, c.surface_2],
        };
        let items: Vec<_> = self
            .colors
            .into_iter()
            .enumerate()
            .map(|(ix, color)| {
                let on_select = on_select.clone();
                let is_sel = selected == Some(ix);
                let ring = swatch_needs_ring(color, &surfaces);
                let sw_id = ElementId::NamedInteger(id.clone(), ix as u64);
                let focus = focusable.then(|| focus::handle(window, cx, &sw_id));
                let el = div()
                    .id(sw_id.clone())
                    .occlude()
                    .size(px(24.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .when(is_sel, |d| d.border_2().border_color(c.text))
                    .child(
                        div()
                            .size(px(if is_sel { 12.0 } else { 18.0 }))
                            .rounded_full()
                            .bg(color)
                            .when(ring, |d| d.border_1().border_color(c.outline_soft)),
                    )
                    .on_click(move |_, window, cx| {
                        if let Some(f) = &on_select {
                            f(ix, window, cx);
                        }
                    });
                focus::wire(el, focus, &sw_id, 12.0, c.accent)
            })
            .collect();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .children(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swatches_that_melt_into_the_surface_get_a_ring_in_every_mode() {
        use theme::{Theme, rgb};
        let (dark, light, oled) = (Theme::dark(), Theme::light(), Theme::oled());
        let white = rgb(0xFFFFFF);
        let near_white = rgb(0xF6F6F8);
        let black = rgb(0x000000);
        let surfaces = |t: &Theme| [t.colors.bg, t.colors.surface_1, t.colors.surface_2];
        // Light mode: white and near-white vanish into the surfaces.
        assert!(swatch_needs_ring(white, &surfaces(&light)));
        assert!(swatch_needs_ring(near_white, &surfaces(&light)));
        // Dark and OLED: a near-black swatch does.
        assert!(swatch_needs_ring(black, &surfaces(&oled)));
        assert!(swatch_needs_ring(rgb(0x1A1A1E), &surfaces(&dark)));
        // The accent reads on all of them: no ring.
        for t in [&dark, &light, &oled] {
            assert!(!swatch_needs_ring(rgb(0x00AAFF), &surfaces(t)));
            assert!(!swatch_needs_ring(rgb(0xE5484D), &surfaces(t)));
        }
        // An explicit surface replaces the default set.
        assert!(swatch_needs_ring(white, &[white]));
        assert!(!swatch_needs_ring(white, &[black]));
        assert!((contrast(white, black) - 21.0).abs() < 1e-3);
    }

    #[test]
    fn slider_maps_pointer_to_range() {
        let v = |x| slider_value(x, 100.0, 200.0, 0.0, 10.0, None, None);
        assert_eq!(v(100.0), 0.0);
        assert_eq!(v(300.0), 10.0);
        assert_eq!(v(200.0), 5.0);
        assert_eq!(v(0.0), 0.0, "clamped left");
        assert_eq!(v(999.0), 10.0, "clamped right");
    }

    #[test]
    fn slider_keys_step_clamp_and_round() {
        // Free slider: 5 % of the range per key press.
        assert_eq!(slider_key_value(50.0, 0.0, 100.0, None, 1.0), 55.0);
        assert_eq!(
            slider_key_value(50.0, 0.0, 100.0, None, -10.0),
            0.0,
            "page down clamps"
        );
        assert_eq!(
            slider_key_value(98.0, 0.0, 100.0, None, 1.0),
            100.0,
            "clamps at the end"
        );
        // Stepped slider: exactly one step, on the grid.
        assert_eq!(slider_key_value(20.0, 0.0, 100.0, Some(10.0), 1.0), 30.0);
        assert_eq!(slider_key_value(23.0, 0.0, 100.0, Some(10.0), -1.0), 10.0);
    }

    #[test]
    fn slider_steps_and_snaps_to_default() {
        let stepped = slider_value(137.0, 100.0, 200.0, 0.0, 100.0, Some(10.0), None);
        assert_eq!(stepped, 20.0);
        // 61.0 is within 2 % of the default 60 -> snaps.
        let snapped = slider_value(
            100.0 + 200.0 * 0.61,
            100.0,
            200.0,
            0.0,
            100.0,
            None,
            Some(60.0),
        );
        assert_eq!(snapped, 60.0);
        let free = slider_value(
            100.0 + 200.0 * 0.70,
            100.0,
            200.0,
            0.0,
            100.0,
            None,
            Some(60.0),
        );
        assert!((free - 70.0).abs() < 1e-3);
    }
}
