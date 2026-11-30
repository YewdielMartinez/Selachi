//! The layout probe itself: it stays quiet on a sound layout and reports the three things the
//! subagent map showed (a text drawn over a widget, an element past the edge of its region, a
//! column of words).

use gpui::{Context, IntoElement, Render, TestAppContext, Window, div, prelude::*, px};

use crate::layout_audit::{audit_scene, check_texts, measure};
use crate::layout_probe::{BoxKind, mark};
use crate::testing;

struct Host {
    broken: bool,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let widget = mark(
            div().w(px(120.0)).h(px(28.0)).flex_none(),
            BoxKind::Widget,
            "button",
            false,
        );
        let row = div().flex().flex_row().gap(px(8.0)).child(widget).child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .child("a note that wraps between its words"),
        );
        let overlap = self.broken.then(|| {
            // a text placed over the button's box
            div()
                .absolute()
                .left(px(10.0))
                .top(px(4.0))
                .child("over the button")
        });
        let past = self.broken.then(|| {
            mark(
                div().w(px(400.0)).h(px(20.0)).flex_none(),
                BoxKind::Widget,
                "too wide",
                false,
            )
        });
        let root = div()
            .relative()
            .w(px(300.0))
            .p(px(8.0))
            .text_size(px(12.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(row)
            .children(past)
            .children(overlap);
        mark(root, BoxKind::Region, "root", false)
    }
}

fn problems(cx: &mut TestAppContext, broken: bool) -> Vec<String> {
    let (_h, vcx) = testing::open_window(cx, move |_, _| Host { broken });
    let frame = measure(vcx, 400.0, 300.0);
    let mut bad = Vec::new();
    let at = |what: &str| what.to_string();
    check_texts(&at, &frame.texts, true, &mut bad);
    audit_scene(&at, &frame, "root", &["root"], &mut bad);
    bad
}

#[gpui::test]
fn a_sound_layout_reports_nothing(cx: &mut TestAppContext) {
    let bad = problems(cx, false);
    assert!(bad.is_empty(), "{bad:?}");
}

#[gpui::test]
fn text_over_a_widget_and_a_widget_past_its_region_are_reported(cx: &mut TestAppContext) {
    let bad = problems(cx, true);
    assert!(
        bad.iter()
            .any(|b| b.contains("over the button") && b.contains("overlaps")),
        "{bad:?}"
    );
    assert!(
        bad.iter()
            .any(|b| b.contains("too wide") && b.contains("past the right edge")),
        "{bad:?}"
    );
}
