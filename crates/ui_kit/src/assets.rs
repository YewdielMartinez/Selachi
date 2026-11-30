//! Embedded assets: the library's pixel icon set (`mk_icons`), the agent marks and the shark logo,
//! served to gpui by path.
//!
//! Register once with `Application::new().with_assets(ui_kit::Assets)`.

use std::borrow::Cow;

use anyhow::Result;
use gpui::{AssetSource, SharedString};

macro_rules! asset {
    ($path:literal, $file:literal) => {
        (
            $path,
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/", $file)).as_slice(),
        )
    };
}

const ASSETS: &[(&str, &[u8])] = &[
    asset!("icons/agents/claude.svg", "icons/agents/claude.svg"),
    asset!("icons/agents/codex.svg", "icons/agents/codex.svg"),
    asset!("icons/agents/gemini.svg", "icons/agents/gemini.svg"),
    asset!("icons/agents/opencode.svg", "icons/agents/opencode.svg"),
    asset!("icons/agents/cursor.svg", "icons/agents/cursor.svg"),
    asset!("icons/agents/copilot.svg", "icons/agents/copilot.svg"),
    asset!("icons/agents/windsurf.svg", "icons/agents/windsurf.svg"),
    asset!(
        "icons/agents/antigravity.svg",
        "icons/agents/antigravity.svg"
    ),
    // The logo is multi-tone, so it is drawn as an image (an svg would be flattened to a mask).
    // One file per mode (DESIGN.md "Logo por modo"): light art for dark/OLED, dark art for light.
    asset!(
        "logo-dark-mode.png",
        "transparent-for-dark-mode/png/128x128@2x.png"
    ),
    asset!(
        "logo-light-mode.png",
        "transparent-for-light-mode/png/128x128@2x.png"
    ),
];

/// The embedded asset source (icons + logos).
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let own = ASSETS
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, data)| *data);
        Ok(own
            .or_else(|| mk_icons::Assets::get(path))
            .map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ASSETS
            .iter()
            .map(|(p, _)| *p)
            .chain(mk_icons::ASSETS.iter().map(|(p, _)| *p))
            .filter(|p| p.starts_with(path))
            .map(SharedString::from)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_and_logo_is_embedded() {
        for icon in crate::Icon::ALL {
            let path = icon.path();
            assert!(Assets.load(&path).unwrap().is_some(), "{path} missing");
        }
        for fi in mk_icons::FileIcon::ALL {
            let path = fi.path();
            assert!(Assets.load(&path).unwrap().is_some(), "{path} missing");
        }
        for mark in crate::AgentMark::ALL {
            let path = mark.path();
            assert!(Assets.load(&path).unwrap().is_some(), "{path} missing");
        }
        for mode in [theme::Mode::Dark, theme::Mode::Light, theme::Mode::Oled] {
            assert!(
                Assets
                    .load(crate::logo::logo_asset(mode))
                    .unwrap()
                    .is_some()
            );
        }
    }
}
