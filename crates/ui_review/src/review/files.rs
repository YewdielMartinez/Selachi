//! The file list pane, its context menu and the line-number cell.
//!
//! Moved out of `review.rs`.

use gpui::{AnyElement, Context, FontWeight, SharedString, div, prelude::*, px};
use theme::Radius;
use ui_kit::{ContextMenu, Icon, MenuItem, ScrollArea, SectionLabel};

use crate::diff::{FileBody, FileDiff, FileStatus};
use crate::tone::{Tone, ink, tint};

use super::{ReviewView, gutter_width};

impl ReviewView {
    fn file_menu_items(&self, i: usize, path: &str, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let this = cx.entity();
        let (name, dir) = self
            .files
            .get(i)
            .map(|f| (f.name().to_owned(), f.dir().to_owned()))
            .unwrap_or_default();
        let show = MenuItem::action("review-ctx-show", "Mostrar este archivo")
            .icon(Icon::Files)
            .on_select(move |_, cx| this.update(cx, |v, cx| v.select(i, cx)));
        let copy = |id: &'static str, label: &'static str, text: String| {
            MenuItem::action(id, label)
                .icon(Icon::Copy)
                .on_select(move |_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()))
                })
        };
        let _ = dir;
        vec![
            show,
            MenuItem::separator(),
            copy("review-ctx-copy-path", "Copiar ruta", path.to_owned()),
            copy("review-ctx-copy-name", "Copiar nombre", name),
        ]
    }

    pub(super) fn file_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let mut list = div().flex().flex_col().gap(px(2.0)).px(px(8.0)).pb(px(8.0));
        for (i, f) in self.files.iter().enumerate() {
            list = list.child(self.file_row(i, f, cx));
        }
        // The rows must not occlude: an occluding row in front of the list hides the wheel from it.
        div()
            .flex_none()
            .w(px(272.0))
            .flex()
            .flex_col()
            .bg(c.surface_1)
            .rounded(px(Radius::SM))
            .m(px(8.0))
            .mr(px(0.0))
            .track_focus(&self.files_focus)
            .child(
                div()
                    .px(px(16.0))
                    .pt(px(14.0))
                    .pb(px(8.0))
                    .child(SectionLabel::new(&theme, "Archivos")),
            )
            .child(
                ScrollArea::new("review-files", &theme)
                    .track_scroll(self.files_scroll.clone())
                    .flex_1()
                    .min_h_0()
                    .child(list),
            )
            .into_any_element()
    }

    fn file_row(&self, i: usize, f: &FileDiff, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
            let selected = i == self.selected;
            let notes = self.notes.for_path(&f.path).len();
            let (mark_bg, mark_fg) = match f.status {
                FileStatus::Added => (
                    tint(&theme, Tone::Success, 0.20),
                    ink(&theme, Tone::Success),
                ),
                FileStatus::Modified => (
                    tint(&theme, Tone::Warning, 0.20),
                    ink(&theme, Tone::Warning),
                ),
                FileStatus::Deleted => (tint(&theme, Tone::Error, 0.20), ink(&theme, Tone::Error)),
            };
            let stats: AnyElement = match f.body {
                FileBody::Text => div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .gap(px(5.0))
                    .text_size(px(ty.ui_size_sm))
                    .font_family(ty.mono_family)
                    .child(
                        div()
                            .text_color(ink(&theme, Tone::Success))
                            .child(SharedString::from(format!("+{}", f.added))),
                    )
                    .child(
                        div()
                            .text_color(ink(&theme, Tone::Error))
                            .child(SharedString::from(format!("\u{2212}{}", f.removed))),
                    )
                    .into_any_element(),
                FileBody::Binary => div()
                    .flex_none()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child("binario")
                    .into_any_element(),
                FileBody::TooLarge => div()
                    .flex_none()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child("grande")
                    .into_any_element(),
            };
            let menu = self.file_menus.get(format!("review-file-{}", f.path));
            let menu_items = self.file_menu_items(i, &f.path, cx);
            let row = div()
                .id(SharedString::from(format!("review-file-{}", f.path)))
                .debug_selector({
                    let sel = format!("review-file-{}", f.path);
                    move || sel
                })
                .group("review-file-row")
                .w_full()
                .h(px(48.0))
                .px(px(10.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .rounded(px(Radius::PILL))
                .cursor_pointer()
                .when(selected, |d| d.bg(c.surface_3))
                .when(!selected, |d| d.hover(move |s| s.bg(c.surface_2)))
                .on_click(cx.listener(move |this, _, _, cx| this.select(i, cx)))
                .child(
                    div()
                        .flex_none()
                        .w(px(20.0))
                        .h(px(20.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(Radius::CHIP))
                        .bg(mark_bg)
                        .text_size(px(ty.ui_size_xs))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(mark_fg)
                        .child(f.status.mark()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(ty.ui_size_md))
                                .text_color(c.text)
                                .child(SharedString::from(f.name().to_owned())),
                        )
                        .when(!f.dir().is_empty(), |d| {
                            d.child(
                                div()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(ty.ui_size_sm))
                                    .text_color(c.muted)
                                    .child(SharedString::from(f.dir().to_owned())),
                            )
                        }),
                )
                .child(stats)
                .when(notes > 0, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .min_w(px(18.0))
                            .h(px(18.0))
                            .px(px(5.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(9.0))
                            .bg(tint(&theme, Tone::Warning, 0.24))
                            .text_size(px(ty.ui_size_xs))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ink(&theme, Tone::Warning))
                            .child(SharedString::from(notes.to_string())),
                    )
                })
                .child(
                    div()
                        .flex_none()
                        .opacity(0.0)
                        .group_hover("review-file-row", |s| s.opacity(1.0))
                        .child(menu.more_button(format!("review-file-{}", f.path), &theme)),
                );
                ContextMenu::new(format!("review-file-ctx-{}", f.path), &theme)
                    .handle(menu.handle())
                    .fill(true)
                    .items(menu_items)
                    .target(row)
                .into_any_element()
    }

    pub(super) fn number_cell(&self, n: Option<usize>, digits: usize) -> AnyElement {
        let ty = self.theme.typography;
        div()
            .flex_none()
            .w(px(gutter_width(digits)))
            .pr(px(10.0))
            .flex()
            .justify_end()
            .text_size(px(ty.ui_size_sm))
            .child(SharedString::from(
                n.map(|n| n.to_string()).unwrap_or_default(),
            ))
            .into_any_element()
    }
}
