//! The Selachi panel contract (docs/PLAN.md sections 16 and 17): a thin shim over [`mk_panels`]
//! (the motion-kit-gpui library), which holds `PanelProvider`, `TabModel`, `PanelRegistry`, `TabInfo`
//! and the rest. The only Selachi-specific piece is the Spanish word of [`format_elapsed`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub use mk_panels::*;

/// Short elapsed time for a row's meta: `ahora`, `5m`, `2h`, `3d`.
pub fn format_elapsed(secs: u64) -> String {
    mk_panels::format_elapsed_with(secs, "ahora")
}

/// Spanish name of a zone, for the panel picker and the "move to…" menu.
pub fn zone_label(zone: PanelZone) -> &'static str {
    match zone {
        PanelZone::Sidebar => "Lateral",
        PanelZone::Main => "Principal",
        PanelZone::Right => "Derecha",
        PanelZone::Bottom => "Abajo",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_formatting_is_spanish() {
        assert_eq!(format_elapsed(0), "ahora");
        assert_eq!(format_elapsed(59), "ahora");
        assert_eq!(format_elapsed(60), "1m");
        assert_eq!(format_elapsed(49 * 60), "49m");
        assert_eq!(format_elapsed(2 * 3_600 + 5), "2h");
        assert_eq!(format_elapsed(3 * 86_400), "3d");
    }

    #[test]
    fn every_zone_has_a_spanish_label() {
        assert_eq!(zone_label(PanelZone::Sidebar), "Lateral");
        assert_eq!(zone_label(PanelZone::Main), "Principal");
        assert_eq!(zone_label(PanelZone::Right), "Derecha");
        assert_eq!(zone_label(PanelZone::Bottom), "Abajo");
    }
}
