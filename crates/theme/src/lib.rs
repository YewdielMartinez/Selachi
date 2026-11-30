//! Selachi design tokens: a thin shim over [`mk_theme`] (the motion-kit-gpui library).
//!
//! The tokens (dark / light / OLED colors, accent derivation, typography, spacing, radii, motion
//! and the embedded fonts) live in the library; this crate keeps the `theme::` path every Selachi
//! crate uses. Selachi-only theme code, if it ever appears, goes here.

pub use mk_theme::*;
