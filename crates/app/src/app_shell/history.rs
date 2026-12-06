//! The "Historial de comandos…" overlay in the shell (ECOSISTEMA 5.7): where it opens, what the
//! active tab tells it, and what Insert / Run / Copy do.

use gpui::{Context, Window};

use super::AppShell;
use crate::hint::Hint;
use crate::history_browser::{HistoryBrowserEvent, HistoryOpen};
use crate::services::Services;
use history_core::NewCommand;

impl AppShell {
    /// Opens the history search on the active project and the user's own commands (the overlay's
    /// default). The palette, the terminal menu and `Ctrl+Alt+R` all open it this way.
    pub(super) fn open_history_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let info = self.active_info(cx);
        let cwd = info
            .as_ref()
            .and_then(|i| i.cwd.as_ref())
            .map(|p| p.display().to_string());
        let project = info
            .as_ref()
            .and_then(|i| i.project_root.as_ref().or(i.cwd.as_ref()))
            .map(|p| p.display().to_string());
        let ctx = HistoryOpen { cwd, project };
        self.history_browser
            .update(cx, |b, cx| b.open(ctx, window, cx));
    }

    pub(super) fn toggle_history_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history_browser.read(cx).is_open() {
            self.history_browser.update(cx, |b, cx| b.close(window, cx));
            return;
        }
        // The shortcut opens the same default scope as the palette.
        let info = self.active_info(cx);
        let cwd = info
            .as_ref()
            .and_then(|i| i.cwd.as_ref())
            .map(|p| p.display().to_string());
        let project = info
            .as_ref()
            .and_then(|i| i.project_root.as_ref().or(i.cwd.as_ref()))
            .map(|p| p.display().to_string());
        let ctx = HistoryOpen { cwd, project };
        self.history_browser
            .update(cx, |b, cx| b.toggle(ctx, window, cx));
    }

    /// `SELACHI_DEMO=history`: seed a throwaway database and open the overlay for a screenshot.
    pub(super) fn run_history_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(db) = cx.try_global::<Services>().and_then(|s| s.history.clone()) {
            let root = std::env::current_dir().unwrap_or_default();
            let project = root.display().to_string();
            let now = history_core::db::now_ms();
            let rows = [
                ("cargo test -p history_core", Some(0), 1_850),
                (
                    "cargo clippy --workspace --all-targets -- -D warnings",
                    Some(0),
                    42_000,
                ),
                ("git status --short", Some(0), 120),
                ("git checkout feature/historial", Some(0), 210),
                ("cargo run -p selachi --example chat_demo", Some(2), 3_400),
                ("npm run build -- --release", Some(1), 18_200),
                ("docker compose logs -f web", Some(0), 900),
                ("rg \"Explicar error\" crates/app/src", Some(0), 80),
            ];
            for (i, (command, code, ms)) in rows.into_iter().enumerate() {
                let _ = db.record(NewCommand {
                    command: command.to_string(),
                    cwd: root.display().to_string(),
                    project: Some(project.clone()),
                    started_ms: Some(now - (i as i64 + 1) * 90_000),
                    exit_code: code,
                    duration_ms: Some(ms),
                    tab: Some("Terminal".into()),
                    session_id: None,
                    // Some of them as an agent would have run them, so the chips have both sides.
                    origin: if command.starts_with("cargo clippy") || command.starts_with("rg ") {
                        term_core::CommandOrigin::Agent
                    } else {
                        term_core::CommandOrigin::User
                    },
                });
            }
            let _ = db.flush();
        }
        self.open_history_browser(window, cx);
    }

    pub(super) fn on_command_history_event(
        &mut self,
        event: HistoryBrowserEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            HistoryBrowserEvent::Insert(line) => self.type_in_active(&line, false, cx),
            HistoryBrowserEvent::Run(line) => self.type_in_active(&line, true, cx),
            HistoryBrowserEvent::Copy(_) => {
                self.show_hint(Hint::text("Comando copiado"), cx);
            }
            HistoryBrowserEvent::Closed => {}
        }
    }
}
