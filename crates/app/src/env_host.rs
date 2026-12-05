//! envkit's host side: the environment panel asks for a terminal with its project's variables.
//!
//! The request comes from a click inside the panel, while its window is being updated, so the
//! work is deferred until that update has finished. The shell window is found by its root type.

use std::path::PathBuf;

use gpui::App;

use crate::app_shell::AppShell;

/// Opens a new terminal tab in `root` with `vars` in its environment, in the Selachi window.
pub fn open_env_terminal(root: PathBuf, vars: Vec<(String, String)>, cx: &mut App) {
    cx.defer(move |cx| {
        let shell = cx
            .windows()
            .into_iter()
            .find_map(|w| w.downcast::<AppShell>());
        let Some(shell) = shell else {
            log::warn!("env: no hay ventana de Selachi para abrir la terminal");
            return;
        };
        // The variables are not logged: only their count.
        log::info!("env: terminal en el proyecto con {} variables", vars.len());
        let result = shell.update(cx, |shell, window, cx| {
            shell.open_env_tab(root, vars, window, cx);
        });
        if let Err(e) = result {
            log::warn!("env: no se pudo abrir la terminal: {e}");
        }
    });
}
