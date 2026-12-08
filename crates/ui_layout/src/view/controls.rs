use gpui::{
    AnyElement, Context, Div, FocusHandle, IntoElement, SharedString, Stateful, Window, div,
    px, transparent_black,
};
use theme::Rgba;
use ui_kit::{Card, InputModality, SectionLabel, SegmentedControl, Slider, Toggle, input_modality};

use super::*;

impl LayoutPanel {
    /// The accent focus ring of a roving list: a 2 px border painted only while the list has the
    /// focus and the last input was the keyboard (the kit's controls draw their own ring).
    pub(super) fn ring(
        &self,
        el: Stateful<Div>,
        focus: &FocusHandle,
        window: &Window,
        radius: f32,
    ) -> Stateful<Div> {
        let c = self.theme.colors;
        let focused = input_modality() == InputModality::Keyboard && focus.is_focused(window);
        el.rounded(px(radius)).border_2().border_color(if focused {
            c.accent.into()
        } else {
            transparent_black()
        })
    }

    /// A labelled settings row: label on the left, control on the right (the shared
    /// [`ui_kit::SettingRow`]: the label wraps, the control never gets covered).
    pub(super) fn row(&self, label: &str, control: impl IntoElement) -> Div {
        div().w_full().child(
            ui_kit::SettingRow::new(&self.theme, SharedString::from(label.to_string()), control)
                .stacked(self.stacked)
                .padded(false)
                .min_height(36.0)
                .regular_label(),
        )
    }

    /// A row whose control is wide (a segmented control of [`WIDE_SEG`] or more segments, or the
    /// panel chips): it always stacks, the label above and the control under it. Side by side, the
    /// control column kept its full width and pushed past the card: the last segment ("Ninguno")
    /// was cut off at the right edge, and the chips ran out on the left.
    pub(super) fn row_wide(&self, label: &str, control: impl IntoElement) -> Div {
        div().w_full().child(
            ui_kit::SettingRow::new(&self.theme, SharedString::from(label.to_string()), control)
                .stacked(true)
                .padded(false)
                .min_height(36.0)
                .regular_label(),
        )
    }

    pub(super) fn group(&self, title: &str, rows: Vec<AnyElement>) -> Div {
        let t = self.theme;
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .px(px(4.0))
                    .child(SectionLabel::new(&t, title.to_string())),
            )
            .child(
                Card::new(&t)
                    .px(px(14.0))
                    .py(px(6.0))
                    .flex()
                    .flex_col()
                    .children(rows),
            )
    }

    /// A segmented control (each segment is a tab stop); `pick` receives the index of the chosen one.
    pub(super) fn seg_core(
        &self,
        key: &str,
        labels: Vec<SharedString>,
        selected: Option<usize>,
        track: Rgba,
        pick: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity();
        let labels_len = labels.len();
        SegmentedControl::new(SharedString::from(key.to_string()), &self.theme, labels)
            .track(track)
            .compact(labels_len >= WIDE_SEG)
            .selected(selected.unwrap_or(usize::MAX))
            .on_change(move |ix, window, cx| this.update(cx, |p, cx| pick(p, ix, window, cx)))
            .into_any_element()
    }

    /// A segmented control over enum values, applied with `set`.
    pub(super) fn seg<T: Clone + PartialEq + 'static>(
        &self,
        key: &str,
        options: &[(T, &'static str)],
        current: Option<T>,
        set: fn(&mut ResolvedLayout, T),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let values: Vec<T> = options.iter().map(|o| o.0.clone()).collect();
        let labels = options.iter().map(|o| SharedString::from(o.1)).collect();
        let selected = current.and_then(|c| values.iter().position(|v| *v == c));
        self.seg_core(
            key,
            labels,
            selected,
            self.theme.colors.surface_2,
            move |p, ix, window, cx| {
                if let Some(v) = values.get(ix).cloned() {
                    p.edit(window, cx, |l| set(l, v));
                }
            },
            cx,
        )
    }

    pub(super) fn toggle(
        &self,
        key: &str,
        value: bool,
        set: fn(&mut ResolvedLayout, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity();
        Toggle::new(SharedString::from(key.to_string()), &self.theme)
            .on(value)
            .on_change(move |v, window, cx| {
                this.update(cx, |p, cx| p.edit(window, cx, |l| set(l, v)))
            })
            .into_any_element()
    }

    /// A slider (arrow keys, `Home` / `End`, `PageUp` / `PageDown` come from the kit) with a value
    /// label; `set` receives the rounded value.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn slider(
        &self,
        key: &str,
        (min, max, step): (f32, f32, f32),
        value: f32,
        default: f32,
        unit: &'static str,
        set: fn(&mut ResolvedLayout, f32),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let this = cx.entity();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(
                Slider::new(SharedString::from(key.to_string()), &t)
                    .range(min, max)
                    .step(step)
                    .value(value)
                    .default_value(default)
                    .width(196.0)
                    .on_change(move |v, window, cx| {
                        this.update(cx, |p, cx| p.edit(window, cx, |l| set(l, v)));
                    }),
            )
            .child(
                div()
                    .w(px(46.0))
                    .flex_none()
                    .text_size(px(t.typography.ui_size_sm))
                    .text_color(t.colors.muted)
                    .child(SharedString::from(format!(
                        "{} {unit}",
                        value.round() as i32
                    ))),
            )
            .into_any_element()
    }
}
