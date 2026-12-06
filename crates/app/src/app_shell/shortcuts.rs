//! What the shell does when the shortcuts or the OS appearance change.

use gpui::{Global, WeakEntity};

use super::*;

// F2 on any tab: open the in-place title editor of the active one.
gpui::actions!(selachi, [RenameActiveTab]);

/// The F2 listener is installed once (the first tab). The chord itself comes from the catalog
/// (`tab.rename`, rebindable in Ajustes › Teclado).
#[derive(Default)]
struct RenameShortcutBound;

impl Global for RenameShortcutBound {}

/// Registers the handler of `RenameActiveTab`. Called once, when the first tab is registered.
pub(super) fn init_rename_shortcut(cx: &mut App, shell: WeakEntity<AppShell>) {
    if cx.try_global::<RenameShortcutBound>().is_some() {
        return;
    }
    cx.set_global(RenameShortcutBound);
    // The F2 binding (catalog id `tab.rename`) is installed by `keybindings::install`.
    cx.on_action(move |_: &RenameActiveTab, cx| {
        let Some(handle) = cx.active_window() else {
            return;
        };
        let shell = shell.clone();
        let _ = handle.update(cx, |_, window, cx| {
            let _ = shell.update(cx, |this, cx| this.begin_rename_active(window, cx));
        });
    });
}

impl AppShell {
    /// The palette lists each action with its shortcut: rebuild the list after a rebinding.
    pub(super) fn refresh_palette_actions(&mut self, cx: &mut Context<Self>) {
        let actions =
            palette::palette_actions_for(&self.config.panels, &self.config.keybindings, cx);
        self.palette.update(cx, |p, _| {
            p.set_source(Arc::new(ui_palette::ActionsSource::new(actions)))
        });
    }

    /// The OS switched between light and dark (a Windows notification, nothing polls): a
    /// "Sistema" theme follows it. Light, Dark and OLED are explicit and stay as they are.
    pub(super) fn os_appearance_changed(
        &mut self,
        appearance: WindowAppearance,
        cx: &mut Context<Self>,
    ) {
        if self.config.appearance.mode == ThemeMode::System {
            self.set_theme(theme_for(&self.config, appearance), cx);
        }
    }
}
