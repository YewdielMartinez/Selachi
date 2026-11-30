//! A reusable layout probe: draw a real view at several widths and assert, without pixels, that
//! its text and widgets are where a person would expect them.
//!
//! What it reads: the boxes the kit's components (and the hosts' regions) report through
//! [`crate::layout_probe`], and what every text element of gpui painted (`gpui::text_probe`).
//!
//! What it checks ([`check_texts`] for any screen, [`audit_scene`] for a region of a screen):
//!
//! * a text is never a column of letters or words, never breaks a word, a one-word text (a number
//!   with its unit, a chip, a status) is one row;
//! * a text paints inside its own box and the box is as tall as the rows it painted (a taller box
//!   leaves an empty gap under the text, a shorter one lets the next element draw over it);
//! * nothing, text or widget, ends past the right edge of the smallest [`BoxKind::Region`] around
//!   it (a row that does not wrap, a button row that does not break into lines);
//! * a text never overlaps another text or a widget it does not sit in, and widgets do not overlap
//!   each other (the stats under the search box);
//! * no vertical gap of more than two line heights between the things of a region.
//!
//! Compiled for tests and the `test-support` feature only.

use gpui::text_probe::TextProbe;
use gpui::{Bounds, Pixels, VisualTestContext, px, size};

use crate::layout_probe::{self, BoxKind, BoxProbe};

/// Tolerance for DPI rounding and 1 px borders.
const TOL: f32 = 1.0;
/// Overlaps thinner than this are anti-aliasing, not a bug.
const OVERLAP_MIN: f32 = 2.0;

/// What a drawn frame reported.
pub struct Frame {
    pub boxes: Vec<BoxProbe>,
    pub texts: Vec<TextProbe>,
    /// Two frames in a row reported the same boxes.
    pub settled: bool,
}

fn f(p: Pixels) -> f32 {
    f32::from(p)
}

/// Lays the window out at `width` x `height` and returns what the last frame reported. Frames are
/// drawn until two in a row report the same boxes (a screen that keeps moving after 24 frames is
/// returned as it is, with `settled == false`).
pub fn measure(vcx: &mut VisualTestContext, width: f32, height: f32) -> Frame {
    vcx.simulate_resize(size(px(width), px(height)));
    let mut last: Option<String> = None;
    let mut frames = 0;
    loop {
        // the shell eases zone widths over a few hundred ms: let the clock run between frames
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(400));
        layout_probe::start();
        gpui::text_probe::start();
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        let (boxes, texts) = (layout_probe::take(), gpui::text_probe::take());
        frames += 1;
        let mut parts: Vec<String> = boxes
            .iter()
            .map(|b| format!("{}|{}|{:?}", b.kind as u8, b.label, b.bounds))
            .collect();
        parts.sort_unstable();
        let key = parts.join(";");
        if std::env::var_os("SELACHI_LAYOUT_DEBUG").is_some()
            && last.as_deref().is_some_and(|l| l != key)
        {
            let prev: std::collections::HashSet<&str> =
                last.as_deref().unwrap_or("").split(';').collect();
            for p in key.split(';').filter(|p| !prev.contains(p)).take(4) {
                eprintln!("frame {frames}: changed {p}");
            }
        }
        let settled = last.as_deref() == Some(key.as_str());
        if (settled && frames >= 3) || frames >= 24 {
            return Frame {
                boxes,
                texts,
                settled,
            };
        }
        last = Some(key);
    }
}

/// A rectangle in logical px: `(left, top, right, bottom)`.
#[derive(Clone, Copy, Debug)]
pub struct R {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl R {
    pub fn of(b: &Bounds<Pixels>) -> R {
        R {
            l: f(b.left()),
            t: f(b.top()),
            r: f(b.right()),
            b: f(b.bottom()),
        }
    }

    pub fn w(&self) -> f32 {
        self.r - self.l
    }

    pub fn h(&self) -> f32 {
        self.b - self.t
    }

    fn cx(&self) -> f32 {
        (self.l + self.r) / 2.0
    }

    fn cy(&self) -> f32 {
        (self.t + self.b) / 2.0
    }

    fn empty(&self) -> bool {
        self.w() <= 0.0 || self.h() <= 0.0
    }

    fn intersect(&self, o: &R) -> R {
        R {
            l: self.l.max(o.l),
            t: self.t.max(o.t),
            r: self.r.min(o.r),
            b: self.b.min(o.b),
        }
    }

    fn has(&self, x: f32, y: f32) -> bool {
        x >= self.l - 0.5 && x <= self.r + 0.5 && y >= self.t - 0.5 && y <= self.b + 0.5
    }

    fn contains(&self, o: &R) -> bool {
        o.l >= self.l - TOL && o.r <= self.r + TOL && o.t >= self.t - TOL && o.b <= self.b + TOL
    }
}

/// Where a text paints, before clipping: its box widened to the text it painted, as tall as the
/// rows it painted.
pub fn painted(t: &TextProbe) -> R {
    let b = R::of(&t.bounds);
    R {
        l: b.l,
        t: b.t,
        r: b.l + b.w().max(f(t.painted_width)),
        b: b.t + t.rows as f32 * f(t.line_height),
    }
}

/// What of a text is actually visible (its painted area inside the clip of its ancestors).
fn visible(t: &TextProbe) -> R {
    painted(t).intersect(&R::of(&t.clip))
}

fn short(s: &str) -> String {
    let s = s.replace('\n', "|");
    if s.chars().count() > 48 {
        format!("{}...", s.chars().take(48).collect::<String>())
    } else {
        s
    }
}

/// Records a problem instead of stopping at the first one.
macro_rules! ensure {
    ($bad:expr, $cond:expr, $($arg:tt)+) => {
        if $cond {
        } else {
            $bad.push(format!($($arg)+));
        }
    };
}

/// The rules about one text on its own. `at` prefixes each message with the screen and width.
/// `strict` adds the two rules a screen has to opt into: the box is as tall as the rows painted,
/// and a text that does not wrap stays inside its box.
pub fn check_texts(
    at: &dyn Fn(&str) -> String,
    texts: &[TextProbe],
    strict: bool,
    bad: &mut Vec<String>,
) {
    for t in texts {
        let w = f(t.bounds.size.width);
        let rows = t.rows;
        let text = short(&t.text);
        ensure!(
            bad,
            !(w < 24.0 && rows > 3),
            "{}",
            at(&format!(
                "text `{text}` is a {w} px wide column of {rows} rows"
            ))
        );
        ensure!(
            bad,
            !t.broke_a_word,
            "{}",
            at(&format!("text `{text}` is broken in the middle of a word"))
        );
        if rows > 1 {
            ensure!(
                bad,
                f(t.painted_width) <= w + TOL,
                "{}",
                at(&format!(
                    "wrapped text `{text}` paints {} px in a {w} px box",
                    f(t.painted_width)
                ))
            );
        }
        ensure!(
            bad,
            !(rows >= 4 && f(t.painted_width) < 100.0 && t.text.chars().count() >= 20),
            "{}",
            at(&format!(
                "text `{text}` is a column of words: {rows} rows, {} px wide, box {:?}",
                f(t.painted_width),
                t.bounds
            ))
        );
        ensure!(
            bad,
            !(rows > 1 && !t.text.trim().contains(char::is_whitespace)),
            "{}",
            at(&format!(
                "one-word text `{text}` is stacked in {rows} rows ({w} px wide box)"
            ))
        );
        if !strict {
            continue;
        }
        let h = f(t.bounds.size.height);
        let want = rows as f32 * f(t.line_height);
        ensure!(
            bad,
            (h - want).abs() <= 2.0,
            "{}",
            at(&format!(
                "text `{text}` has a {h} px tall box for {rows} painted rows ({want} px): {}",
                if h > want {
                    "an empty gap under it"
                } else {
                    "the next element draws over it"
                }
            ))
        );
        ensure!(
            bad,
            t.wraps || f(t.painted_width) <= w + TOL,
            "{}",
            at(&format!(
                "text `{text}` does not wrap and paints {} px in a {w} px box (no ellipsis, clipped or running out)",
                f(t.painted_width)
            ))
        );
    }
}

/// An element of the scene: a text or a widget, with what it occupies.
#[derive(Clone, Debug)]
struct Item {
    what: String,
    is_text: bool,
    /// Where it paints, before clipping.
    full: R,
    /// What of it shows.
    shown: R,
    line_height: f32,
}

fn items(frame: &Frame) -> Vec<Item> {
    let mut v: Vec<Item> = frame
        .texts
        .iter()
        .map(|t| Item {
            what: format!("text `{}`", short(&t.text)),
            is_text: true,
            full: painted(t),
            shown: visible(t),
            line_height: f(t.line_height),
        })
        .collect();
    v.extend(
        frame
            .boxes
            .iter()
            .filter(|b| matches!(b.kind, BoxKind::Widget | BoxKind::Field | BoxKind::Select))
            .map(|b| Item {
                what: format!("{:?} `{}`", b.kind, short(&b.label)),
                is_text: false,
                full: R::of(&b.bounds),
                shown: R::of(&b.bounds),
                line_height: 20.0,
            }),
    );
    v
}

/// Checks the things inside the regions called `scope` (every region with that label).
/// `gap_scopes` are regions whose content must be a continuous flow: no vertical gap of more than
/// two line heights between what they hold.
pub fn audit_scene(
    at: &dyn Fn(&str) -> String,
    frame: &Frame,
    scope: &str,
    gap_scopes: &[&str],
    bad: &mut Vec<String>,
) {
    let regions: Vec<(&str, R)> = frame
        .boxes
        .iter()
        .filter(|b| b.kind == BoxKind::Region)
        .map(|b| (b.label.as_str(), R::of(&b.bounds)))
        .collect();
    let scopes: Vec<R> = regions
        .iter()
        .filter(|(l, _)| *l == scope)
        .map(|(_, r)| *r)
        .collect();
    ensure!(
        bad,
        !scopes.is_empty(),
        "{}",
        at(&format!("region `{scope}` was not drawn"))
    );
    let in_scope = |r: &R| scopes.iter().any(|s| s.has(r.l + 1.0, r.t + 1.0));
    // the smallest region around a point
    let region_at = |r: &R| {
        regions
            .iter()
            .filter(|(_, g)| g.has(r.l + 1.0, r.t + 1.0))
            .min_by(|a, b| (a.1.w() * a.1.h()).total_cmp(&(b.1.w() * b.1.h())))
    };
    let all = items(frame);
    let items: Vec<&Item> = all.iter().filter(|i| in_scope(&i.full)).collect();

    // nested regions fit in their parent
    for (label, r) in &regions {
        if !in_scope(r) {
            continue;
        }
        let parent = regions
            .iter()
            .filter(|(_, g)| g.w() * g.h() > r.w() * r.h() + 1.0 && g.has(r.l + 1.0, r.t + 1.0))
            .min_by(|a, b| (a.1.w() * a.1.h()).total_cmp(&(b.1.w() * b.1.h())));
        if let Some((pl, p)) = parent {
            ensure!(
                bad,
                r.r <= p.r + TOL,
                "{}",
                at(&format!(
                    "region `{label}` ends at {} past its container `{pl}` ({})",
                    r.r, p.r
                ))
            );
        }
    }
    // nothing past the right edge of its region
    for i in &items {
        if let Some((label, g)) = region_at(&i.full) {
            ensure!(
                bad,
                i.full.r <= g.r + TOL,
                "{}",
                at(&format!(
                    "{} ends at {} past the right edge of `{label}` ({})",
                    i.what, i.full.r, g.r
                ))
            );
        }
    }
    // overlaps
    for (a_ix, a) in items.iter().enumerate() {
        for b in items.iter().skip(a_ix + 1) {
            let x = a.shown.intersect(&b.shown);
            if x.empty() || x.w() < OVERLAP_MIN || x.h() < OVERLAP_MIN {
                continue;
            }
            // a text inside a widget is its label; a widget inside a widget is a part of it
            let nested = |inner: &Item, outer: &Item| {
                !outer.is_text
                    && outer.full.contains(&inner.shown)
                    && outer.full.has(inner.shown.cx(), inner.shown.cy())
            };
            if nested(a, b) || nested(b, a) {
                continue;
            }
            bad.push(at(&format!(
                "{} overlaps {} ({}x{} px)",
                a.what,
                b.what,
                x.w().round(),
                x.h().round()
            )));
        }
    }
    // a text that belongs to a widget (its centre is inside) stays inside it
    for t in items.iter().filter(|i| i.is_text) {
        for w in items.iter().filter(|i| !i.is_text) {
            if w.full.has(t.shown.cx(), t.shown.cy()) && !t.shown.empty() {
                ensure!(
                    bad,
                    t.full.r <= w.full.r + TOL,
                    "{}",
                    at(&format!(
                        "{} runs out of {} (text ends at {}, widget at {})",
                        t.what, w.what, t.full.r, w.full.r
                    ))
                );
            }
        }
    }
    // vertical gaps inside a flow
    for gs in gap_scopes {
        let flows: Vec<R> = regions
            .iter()
            .filter(|(l, g)| l == gs && in_scope(g))
            .map(|(_, g)| *g)
            .collect();
        for flow in flows {
            let mut rows: Vec<&Item> = items
                .iter()
                .copied()
                .filter(|i| !i.shown.empty() && flow.has(i.shown.cx(), i.shown.cy()))
                .collect();
            rows.sort_by(|a, b| a.shown.t.total_cmp(&b.shown.t));
            let mut reach: Option<(f32, &Item)> = None;
            for i in rows {
                if let Some((bottom, above)) = reach {
                    let gap = i.shown.t - bottom;
                    let limit = 2.0 * above.line_height.max(i.line_height);
                    ensure!(
                        bad,
                        gap <= limit,
                        "{}",
                        at(&format!(
                            "{} px empty gap in `{gs}` between {} (ends at {bottom}) and {} (starts at {})",
                            gap.round(),
                            above.what,
                            i.what,
                            i.shown.t
                        ))
                    );
                }
                reach = match reach {
                    Some((b, a)) if b >= i.shown.b => Some((b, a)),
                    _ => Some((i.shown.b, i)),
                };
            }
        }
    }
}
