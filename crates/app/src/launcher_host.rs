//! The launcher panel's host side: a click on play / stop / restart asks the shell to act.
//!
//! The request comes from a click inside the panel, while its window is being updated, so the
//! work is deferred until that update has finished. The shell window is found by its root type.

use gpui::App;
use ui_launcher::LauncherAction;

use crate::app_shell::AppShell;

/// Runs `action` in the Selachi window.
pub fn run_action(action: LauncherAction, cx: &mut App) {
    cx.defer(move |cx| {
        let shell = cx
            .windows()
            .into_iter()
            .find_map(|w| w.downcast::<AppShell>());
        let Some(shell) = shell else {
            log::warn!("launcher: no hay ventana de Selachi para abrir la terminal");
            return;
        };
        let result = shell.update(cx, |shell, window, cx| {
            shell.launcher_action(action, window, cx);
        });
        if let Err(e) = result {
            log::warn!("launcher: no se pudo ejecutar: {e}");
        }
    });
}

/// Opens the launcher panel on `project` (with its add form when `form`): the sidebar's "+".
pub fn open_panel(project: std::path::PathBuf, form: bool, cx: &mut App) {
    cx.defer(move |cx| {
        let shell = cx
            .windows()
            .into_iter()
            .find_map(|w| w.downcast::<AppShell>());
        let Some(shell) = shell else { return };
        let result = shell.update(cx, |shell, window, cx| {
            shell.launcher_add(project, form, window, cx);
        });
        if let Err(e) = result {
            log::warn!("launcher: no se pudo abrir el panel: {e}");
        }
    });
}
