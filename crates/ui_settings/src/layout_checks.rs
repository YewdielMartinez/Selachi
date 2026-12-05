//! The layout contract of a settings screen, as checks over what the components reported
//! (`ui_kit::layout_probe`) and what gpui painted (`gpui::text_probe`):
//!
//! * (a) every control stays inside its card and its row;
//! * (b) the controls of a group that sit beside their text share one right edge (+-1 px);
//! * (c) no text box is a column: narrower than 24 px with more than 3 rows;
//! * (d) no label of a row's control is cut by the clip it sits in (a control pushed out of its card);
//! * a wrapped text never paints wider than its box or breaks a word, a field never collapses,
//!   a pill is one row, and a text column never runs under its own control.
//!
//! The text rules that are not about a card (no letter column, no broken word, a wrapped text inside
//! its box) live in `ui_kit::layout_audit`, the probe the subagent map tests use too.
//!
//! Shared by the settings view tests (`layout_tests`, a demo window with a test font) and by the
//! window test of the real `AppShell` (the `selachi` crate, with the Settings tab open), so both
//! prove the same thing.

use gpui::{Bounds, Pixels, VisualTestContext};
use ui_kit::layout_probe::{BoxKind, BoxProbe};

const EDGE_TOLERANCE: f32 = 1.0;

/// Records a problem instead of stopping at the first one.
macro_rules! ensure {
    ($bad:expr, $cond:expr, $($arg:tt)+) => {
        if $cond {
        } else {
            $bad.push(format!($($arg)+));
        }
    };
}

fn f(p: Pixels) -> f32 {
    f32::from(p)
}

/// Lays the screen out at `width` (tall window) and returns the boxes and texts of the last frame.
pub fn measure(
    vcx: &mut VisualTestContext,
    width: f32,
) -> (Vec<BoxProbe>, Vec<gpui::text_probe::TextProbe>, bool) {
    let frame = ui_kit::layout_audit::measure(vcx, width, 6000.0);
    (frame.boxes, frame.texts, frame.settled)
}

fn contains(b: &Bounds<Pixels>, x: f32, y: f32) -> bool {
    x >= f(b.left()) - 0.5
        && x <= f(b.right()) + 0.5
        && y >= f(b.top()) - 0.5
        && y <= f(b.bottom()) + 0.5
}

fn area(b: &Bounds<Pixels>) -> f32 {
    f(b.size.width) * f(b.size.height)
}

/// The smallest card around the point `(x, y)`.
fn card_at(boxes: &[BoxProbe], x: f32, y: f32) -> Option<&BoxProbe> {
    boxes
        .iter()
        .filter(|b| b.kind == BoxKind::Card && contains(&b.bounds, x, y))
        .min_by(|a, b| area(&a.bounds).total_cmp(&area(&b.bounds)))
}

pub fn check(
    screen: &dyn std::fmt::Debug,
    width: f32,
    boxes: &[BoxProbe],
    texts: &[gpui::text_probe::TextProbe],
    settled: bool,
    bad: &mut Vec<String>,
) {
    let at = |what: &str| format!("{screen:?} at {width}px: {what}");
    ensure!(bad, !boxes.is_empty(), "{}", at("nothing reported its box"));
    ensure!(
        bad,
        settled,
        "{}",
        at(
            "the layout never settled (it changes on every frame: a width probe and a stacking switch feed each other)"
        )
    );
    // (a) controls inside their card; (b) one right edge per group.
    let mut edges: Vec<(String, String, f32)> = Vec::new();
    for c in boxes.iter().filter(|b| b.kind == BoxKind::Control) {
        let b = &c.bounds;
        let (cx, cy) = (f(b.left()) + 1.0, f(b.top()) + 1.0);
        let Some(card) = card_at(boxes, cx, cy) else {
            continue;
        };
        ensure!(
            bad,
            f(b.left()) >= f(card.bounds.left()) - EDGE_TOLERANCE
                && f(b.right()) <= f(card.bounds.right()) + EDGE_TOLERANCE,
            "{}",
            at(&format!(
                "control of `{}` [{}..{}] leaves card `{}` [{}..{}]",
                c.label,
                f(b.left()),
                f(b.right()),
                card.label,
                f(card.bounds.left()),
                f(card.bounds.right())
            ))
        );
        // A control that wrapped under its text counts as stacked (its left edge is the text's).
        let text = boxes.iter().find(|t| {
            t.kind == BoxKind::Text
                && t.label == c.label
                && f(t.bounds.top()) <= f(b.bottom())
                && f(t.bounds.bottom()) >= f(b.top()) - 40.0
                && (f(t.bounds.top()) - f(b.top())).abs() < 80.0
        });
        let wrapped = text.is_some_and(|t| f(b.top()) >= f(t.bounds.bottom()) - 1.0);
        if !c.stacked && !wrapped {
            edges.push((card.label.clone(), c.label.clone(), f(b.right())));
        }
    }
    let mut cards: Vec<&str> = edges.iter().map(|(c, _, _)| c.as_str()).collect();
    cards.sort_unstable();
    cards.dedup();
    for card in cards {
        let group: Vec<_> = edges.iter().filter(|(c, _, _)| c == card).collect();
        let first = group[0].2;
        for (_, label, right) in &group {
            ensure!(
                bad,
                (right - first).abs() <= EDGE_TOLERANCE,
                "{}",
                at(&format!(
                    "controls in card `{card}` do not share a right edge: `{}` ends at {first}, `{label}` at {right}",
                    group[0].1
                ))
            );
        }
    }
    // A text column never runs under its own control.
    for row in boxes
        .iter()
        .filter(|b| b.kind == BoxKind::Row && !b.stacked)
    {
        // (a wrapped control is under the text: nothing to compare)
        let inside = |k: BoxKind| {
            boxes.iter().find(|b| {
                b.kind == k
                    && b.label == row.label
                    && contains(
                        &row.bounds,
                        f(b.bounds.left()) + 0.5,
                        f(b.bounds.top()) + 0.5,
                    )
            })
        };
        if let (Some(t), Some(c)) = (inside(BoxKind::Text), inside(BoxKind::Control)) {
            if f(c.bounds.top()) >= f(t.bounds.bottom()) - 1.0 {
                continue;
            }
            ensure!(
                bad,
                f(t.bounds.right()) <= f(c.bounds.left()) + EDGE_TOLERANCE,
                "{}",
                at(&format!(
                    "text of `{}` ends at {} but its control starts at {}",
                    row.label,
                    f(t.bounds.right()),
                    f(c.bounds.left())
                ))
            );
        }
    }
    // (a2) a control never leaves its row: a row that cannot hold its control (a segmented control
    // wider than the card) must stack it under the text instead.
    for c in boxes.iter().filter(|b| b.kind == BoxKind::Control) {
        let (x, y) = (f(c.bounds.left()) + 1.0, f(c.bounds.top()) + 1.0);
        let row = boxes
            .iter()
            .filter(|b| b.kind == BoxKind::Row && contains(&b.bounds, x, y))
            .min_by(|a, b| area(&a.bounds).total_cmp(&area(&b.bounds)));
        if let Some(row) = row {
            ensure!(
                bad,
                f(c.bounds.right()) <= f(row.bounds.right()) + EDGE_TOLERANCE,
                "{}",
                at(&format!(
                    "control of `{}` ends at {} past its row at {}",
                    c.label,
                    f(c.bounds.right()),
                    f(row.bounds.right())
                ))
            );
        }
    }
    // Fields and drop-downs never collapse.
    for b in boxes
        .iter()
        .filter(|b| matches!(b.kind, BoxKind::Field | BoxKind::Select))
    {
        ensure!(
            bad,
            f(b.bounds.size.width) >= 48.0 && f(b.bounds.size.height) >= 20.0,
            "{}",
            at(&format!("{:?} collapsed to {:?}", b.kind, b.bounds))
        );
    }
    // (c) no column of text, no broken word, a wrapped text stays inside its box (the generic rules
    // of `ui_kit::layout_audit`); nothing paints out of its card.
    ui_kit::layout_audit::check_texts(&at, texts, false, bad);
    // (d) no control label is cut by the box it sits in: a segment or a chip pushed past its card
    // paints outside its clip and is lost (the user sees "Ninguno" cut at the right edge). Text
    // outside a control (a heading, a description) is not checked here.
    for t in texts {
        let clip = &t.clip;
        let (x, y) = (f(t.bounds.left()) + 1.0, f(t.bounds.top()) + 1.0);
        // Only the control column of a row (segments, chips, switches): a caption elsewhere (a tab
        // title, a heading) is not a control.
        let in_control = boxes
            .iter()
            .any(|b| b.kind == BoxKind::Control && contains(&b.bounds, x, y));
        ensure!(
            bad,
            !in_control
                || (f(t.bounds.right()) <= f(clip.right()) + EDGE_TOLERANCE
                    && f(t.bounds.left()) >= f(clip.left()) - EDGE_TOLERANCE),
            "{}",
            at(&format!(
                "label `{}` [{}..{}] of a control is cut by its clip [{}..{}]",
                t.text.replace('\n', "|"),
                f(t.bounds.left()),
                f(t.bounds.right()),
                f(clip.left()),
                f(clip.right())
            ))
        );
    }
    for t in texts {
        // a group title (the label above a card) is one row
        ensure!(
            bad,
            !(t.rows > 1
                && boxes
                    .iter()
                    .any(|b| b.kind == BoxKind::Card && !b.label.is_empty() && b.label == t.text)),
            "{}",
            at(&format!(
                "group title `{}` wraps into {} rows",
                t.text, t.rows
            ))
        );
        let (x, y) = (f(t.bounds.left()) + 1.0, f(t.bounds.top()) + 1.0);
        if let Some(card) = card_at(boxes, x, y) {
            let right = f(t.bounds.left()) + f(t.bounds.size.width).max(f(t.painted_width));
            ensure!(
                bad,
                right <= f(card.bounds.right()) + EDGE_TOLERANCE,
                "{}",
                at(&format!(
                    "text `{}` reaches {right}, past card `{}` ending at {}",
                    t.text.replace('\n', "|"),
                    card.label,
                    f(card.bounds.right())
                ))
            );
        }
    }
}
