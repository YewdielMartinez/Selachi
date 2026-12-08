use super::resolve::ResolvedLayout;
use super::types::*;

// ---------------------------------------------------------------------------
// Wireframe
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Zone {
    Rail,
    /// Sidebar content. With `tabs_position = sidebar` the lower part of the
    /// sidebar is reported as [`Zone::Tabs`].
    Sidebar,
    Tabs,
    /// One pane of the split area (several `Main` rects for split layouts).
    Main,
    Right,
    Status,
}

/// A rectangle in a 0..100 x 0..100 space (origin top-left).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WireRect {
    pub zone: Zone,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

const WIRE_RAIL_W: f32 = 6.0;
const WIRE_RIGHT_W: f32 = 22.0;
const WIRE_TABS_H: f32 = 7.0;
/// Fraction of the sidebar that keeps its sections when tabs live in it.
const WIRE_SIDEBAR_SECTIONS: f32 = 0.4;
/// Window width the sidebar `width_px` is scaled against.
const WIRE_REF_WIDTH_PX: f32 = 1280.0;

/// Where each zone goes, in a 0..100 unit space, for preset thumbnails. Pure.
/// The rects tile the whole square without overlapping; in zen mode the chrome
/// is not drawn (it only appears on hover), so `Main` fills everything.
pub fn wireframe(l: &ResolvedLayout) -> Vec<WireRect> {
    let mut out = Vec::new();
    let status_h = match l.bottom_bar {
        BottomBar::Compact => 6.0,
        BottomBar::Full => 11.0,
        BottomBar::Hidden => 0.0,
    };
    let body_h = 100.0 - status_h;
    let rect = |zone, x, y, w, h| WireRect { zone, x, y, w, h };
    let mut left = 0.0_f32;
    let mut right = 100.0_f32;

    if l.rail == RailVisibility::Visible && !l.zen {
        out.push(rect(Zone::Rail, 0.0, 0.0, WIRE_RAIL_W, body_h));
        left = WIRE_RAIL_W;
    }
    if !l.zen && l.sidebar.side != SidebarSide::Hidden {
        let width = l
            .sidebar
            .width_px
            .clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
        let sw = f32::from(width) / WIRE_REF_WIDTH_PX * 100.0;
        let x = if l.sidebar.side == SidebarSide::Left {
            let x = left;
            left += sw;
            x
        } else {
            right -= sw;
            right
        };
        // With nested tabs the rows live inside the spaces: one full-height sidebar.
        if l.tabs_position == TabsPosition::Sidebar && !l.sidebar.nested_tabs {
            let top = body_h * WIRE_SIDEBAR_SECTIONS;
            out.push(rect(Zone::Sidebar, x, 0.0, sw, top));
            out.push(rect(Zone::Tabs, x, top, sw, body_h - top));
        } else {
            out.push(rect(Zone::Sidebar, x, 0.0, sw, body_h));
        }
    }
    if l.right_panel.is_some() {
        right -= WIRE_RIGHT_W;
        out.push(rect(Zone::Right, right, 0.0, WIRE_RIGHT_W, body_h));
    }

    let width = right - left;
    let mut top = 0.0;
    if l.tabs_position == TabsPosition::Top && !l.zen {
        out.push(rect(Zone::Tabs, left, 0.0, width, WIRE_TABS_H));
        top = WIRE_TABS_H;
    }
    let (x, y, w, h) = (left, top, width, body_h - top);
    let (hw, hh) = (w / 2.0, h / 2.0);
    let main = |x, y, w, h| rect(Zone::Main, x, y, w, h);
    match l.splits {
        Splits::Single => out.push(main(x, y, w, h)),
        Splits::TwoVertical => {
            out.push(main(x, y, hw, h));
            out.push(main(x + hw, y, hw, h));
        }
        Splits::TwoHorizontal => {
            out.push(main(x, y, w, hh));
            out.push(main(x, y + hh, w, hh));
        }
        Splits::OneAndTwoStacked => {
            out.push(main(x, y, hw, h));
            out.push(main(x + hw, y, hw, hh));
            out.push(main(x + hw, y + hh, hw, hh));
        }
        Splits::Grid2x2 => {
            out.push(main(x, y, hw, hh));
            out.push(main(x + hw, y, hw, hh));
            out.push(main(x, y + hh, hw, hh));
            out.push(main(x + hw, y + hh, hw, hh));
        }
    }
    if status_h > 0.0 {
        out.push(rect(Zone::Status, 0.0, body_h, 100.0, status_h));
    }
    out
}
