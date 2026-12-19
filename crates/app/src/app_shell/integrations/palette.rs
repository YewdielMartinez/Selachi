//! The inline hint, the command palette and the "typing" helpers, the environment / API / search
//! entry points. Moved out of `integrations.rs`.

use super::*;
use crate::hint::HintAction;
use ui_search::SearchProvider as ProjectSearchProvider;

/// The `search` panel provider, kept alive so every «Buscar en el proyecto» goes to the same panel
/// (and so a `SearchText` can seed its query before the first build).
struct SearchUi {
    provider: ProjectSearchProvider,
}

impl gpui::Global for SearchUi {}

impl AppShell {
    // ------------------------------------------------------------------------------------
    // Inline hint
    // ------------------------------------------------------------------------------------

    /// Shows `hint` above the status bar for a few seconds (replacing the previous one).
    pub(in crate::app_shell) fn show_hint(&mut self, hint: Hint, cx: &mut Context<Self>) {
        self.prompts.hint = Some(hint);
        // Replacing the task restarts the one-shot timer.
        self.prompts.hint_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HINT_FOR).await;
            this.update(cx, |shell, cx| {
                shell.prompts.hint = None;
                shell.prompts.hint_task = None;
                shell.refresh(cx);
            })
            .ok();
        }));
        self.refresh(cx);
    }

    pub(in crate::app_shell) fn dismiss_hint(&mut self, cx: &mut Context<Self>) {
        if self.prompts.hint.take().is_some() {
            self.prompts.hint_task = None;
            self.refresh(cx);
        }
    }

    pub(in crate::app_shell) fn run_hint_action(
        &mut self,
        action: HintAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            HintAction::Cd(dir) => self.type_in_active(&crate::palette::cd_line(&dir), true, cx),
            HintAction::StopThreadProcs(owner) => self.stop_thread_procs(owner, cx),
            HintAction::OpenSchedules => self.open_schedule_list(window, cx),
            HintAction::SendExpiredSchedules => self.send_expired_schedules(cx),
            HintAction::DiscardExpiredSchedules => self.discard_expired_schedules(cx),
            HintAction::CompleteTask { note, line } => self.complete_note_task(note, line, cx),
        }
        self.dismiss_hint(cx);
    }

    // ------------------------------------------------------------------------------------
    // Command palette
    // ------------------------------------------------------------------------------------

    pub(in crate::app_shell) fn toggle_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let info = self.active_info(cx);
        let ctx = ui_palette::OpenContext {
            cwd: info.as_ref().and_then(|i| i.cwd.clone()),
            project_root: info.and_then(|i| i.project_root),
            tabs: self.infos(cx),
            active_tab: self.active_id(),
            initial: String::new(),
        };
        self.palette.update(cx, |p, cx| p.toggle(ctx, window, cx));
    }

    /// Types `text` in the active terminal.
    pub(in crate::app_shell) fn type_in_active(
        &mut self,
        text: &str,
        enter: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.active_terminal() {
            tab.update(cx, |t, cx| t.input(text, enter, cx));
        }
    }

    /// Like [`Self::type_in_active`], for a command an agent, the chat or a task submits: with
    /// `enter`, the command it starts is recorded in the history as `origin`'s, not the user's.
    pub(in crate::app_shell) fn type_in_active_as(
        &mut self,
        text: &str,
        enter: bool,
        origin: term_core::CommandOrigin,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.active_terminal() {
            tab.update(cx, |t, cx| t.input_as(text, enter, origin, cx));
        }
    }

    /// "Entorno: revisar .env": shows the environment panel (opens the right panel if it is not shown).
    pub(super) fn open_env_panel(&mut self, cx: &mut Context<Self>) {
        let id = PanelId::new(ui_env::PANEL_ID);
        if !self.right_panel_active(&id) {
            self.toggle_right_panel(id, cx);
        }
    }

    /// "API: ejecutar petición…": runs the request under the active viewer's line (or the first
    /// request of an `.http` / `.rest` file shown as source) in the API Runner panel.
    pub(super) fn open_http_from_palette(&mut self, cx: &mut Context<Self>) {
        let viewer = self
            .active_id()
            .and_then(|tab| self.slot(tab))
            .and_then(|s| s.handle.downcast::<ViewerTab>());
        let Some(viewer) = viewer else {
            self.show_hint(Hint::text("La pestaña activa no es un archivo"), cx);
            return;
        };
        let (path, line) = {
            let tab = viewer.read(cx);
            let path = tab.path().to_path_buf();
            let line = tab.viewer().read(cx).top_line();
            (path, line)
        };
        if !ui_http::is_http_path(&path) {
            self.show_hint(Hint::text("El archivo activo no es .http ni .rest"), cx);
            return;
        }
        ui_http::launch(cx, path, line);
        let id = PanelId::new(ui_http::PANEL_ID);
        if !self.right_panel_active(&id) {
            self.toggle_right_panel(id, cx);
        } else {
            // Already on screen: repaint it so its next render picks up the pending run.
            self.refresh(cx);
        }
    }

    /// "Probar en API" on a chat code block: the block is parsed (`curl` or `.http`) and loaded in
    /// the API Runner as an in-memory draft, ready for "Ejecutar". Nothing is written or sent.
    pub(in crate::app_shell) fn open_in_api(
        &mut self,
        text: &str,
        kind: ui_chat::ApiRequestKind,
        cx: &mut Context<Self>,
    ) {
        let http_block = matches!(kind, ui_chat::ApiRequestKind::Http);
        if !ui_http::load_scratch_text(cx, text, http_block) {
            self.show_hint(Hint::text("No se pudo leer la petición del bloque"), cx);
            return;
        }
        let id = PanelId::new(ui_http::PANEL_ID);
        if !self.right_panel_active(&id) {
            self.toggle_right_panel(id, cx);
        } else {
            // Already on screen: repaint it so its next render picks up the draft.
            self.refresh(cx);
        }
    }

    /// "Buscar en el proyecto" (palette, Ctrl+Shift+F, or `ViewerEvent::SearchText`): shows the
    /// `search` panel and, when `text` is not empty, puts it in its query box. The provider is
    /// registered lazily the first time so the panel exists even though `main.rs` predates it.
    pub(crate) fn open_project_search(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.try_global::<PanelRegistry>().is_none() {
            self.show_hint(Hint::text("Los paneles no están montados todavía"), cx);
            return;
        }
        let provider = match cx.try_global::<SearchUi>() {
            Some(ui) => ui.provider.clone(),
            None => {
                let (tx, mut rx) = futures::channel::mpsc::unbounded();
                let provider = ProjectSearchProvider::new().on_event(move |ev, _| {
                    let _ = tx.unbounded_send(ev.clone());
                });
                cx.update_global::<PanelRegistry, _>(|registry, _| {
                    registry.register(provider.clone());
                });
                cx.set_global(SearchUi {
                    provider: provider.clone(),
                });
                // The panel's events (open a file at a line, mention in the chat) go through the
                // same handler the tree and the viewer use.
                cx.spawn_in(window, async move |this, cx| {
                    while let Some(ev) = rx.next().await {
                        if this
                            .update_in(cx, |shell, window, cx| {
                                shell.on_viewer_event(ev, window, cx)
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                provider
            }
        };
        if !text.trim().is_empty() {
            provider.set_query(text, cx);
        }
        self.show_panel(PanelId::new(ui_viewer::SEARCH_PANEL_ID), window, cx);
    }

    /// Handles what the palette picked (it emits and closes; focus is already back on the terminal).
    pub(in crate::app_shell) fn on_palette(
        &mut self,
        event: ui_palette::PaletteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ui_palette::PaletteEvent as E;
        match event {
            E::RunCommand { line, cwd, new_tab } => {
                if new_tab {
                    self.open_tab(cwd, window, cx);
                } else if let Some(dir) = cwd.filter(|d| Some(d) != self.active_cwd(cx).as_ref()) {
                    self.type_in_active(&crate::palette::cd_line(&dir), true, cx);
                }
                self.type_in_active(&line, true, cx);
            }
            E::RunTask {
                label,
                line,
                cwd,
                new_tab,
            } => self.run_task(label, line, cwd, new_tab, window, cx),
            E::InsertText(text) => self.type_in_active(&text, false, cx),
            E::OpenPath { path, new_tab } => {
                if new_tab {
                    self.open_tab(Some(path), window, cx);
                } else {
                    self.type_in_active(&crate::palette::cd_line(&path), true, cx);
                }
            }
            E::FocusTab(id) => self.select_tab(id, window, cx),
            E::ApplyPreset(preset) => {
                let mut layout = self.config.layout.clone();
                layout.select_preset(preset);
                self.set_layout_config(layout, true, cx);
            }
            E::GitAction(action) => {
                // The command is typed where the user can see it. Sensitive ones (commit, push,
                // pull, switch...) are left at the prompt without Enter: pressing it is the
                // confirmation.
                let line = crate::palette::shell_line(&action.argv());
                let sensitive = action.is_sensitive();
                self.type_in_active(&line, !sensitive, cx);
            }
            E::Action(id) => self.run_action(id.as_ref(), window, cx),
            E::Closed => {
                // File mode (Ctrl+P) took the `>` scope over: put the host actions, git commands
                // and presets back so every later palette opening is normal again.
                self.restore_palette_sources_if_file_mode(cx);
                // The palette closes right after an action that opened a menu or a dialog: those
                // keep the focus they just took. The same goes for a panel: "Panel: …" focuses its
                // zone, and stealing it back to the terminal would undo that.
                if self.projects.overlay_open()
                    || self.prompts.new_tab_menu
                    || self.current_zone(window, cx) == Zone::Right
                {
                    return;
                }
                // Focus went back to what had it; make sure that is the terminal.
                if let Some(slot) = self.active_id().and_then(|id| self.slot(id)) {
                    slot.handle.focus(window, cx);
                }
            }
        }
    }

    /// "Archivo activo: …" from the palette: the file of the active viewer tab, through the shell.
    fn run_active_file_action(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(action) = ui_viewer::OpenAction::ALL
            .into_iter()
            .find(|a| id == format!("{}{}", action_id::FILE_PREFIX, a.id()))
        else {
            return;
        };
        let viewer = self
            .active_id()
            .and_then(|tab| self.slot(tab))
            .and_then(|s| s.handle.downcast::<ViewerTab>());
        let Some(viewer) = viewer else {
            self.show_hint(Hint::text("La pestaña activa no es un archivo"), cx);
            return;
        };
        let (path, theme) = {
            let tab = viewer.read(cx);
            (tab.path().to_path_buf(), tab.viewer().read(cx).theme())
        };
        if let Err(message) = ui_viewer::open_in_shell(action, &path, &theme) {
            self.show_hint(Hint::text(message), cx);
        }
    }

    fn run_action(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match id {
            action_id::TAB_NEW => self.open_new_tab_menu(window, cx),
            action_id::TAB_NEW_TERMINAL => self.new_tab_here(window, cx),
            action_id::CHAT_NEW => {
                let project = self.new_chat_project(cx);
                self.new_chat_tab(project, window, cx);
            }
            action_id::PROJECT_ADD => self.open_add_project_menu(None, window, cx),
            action_id::TAB_CLOSE => {
                if let Some(t) = self.active_id() {
                    self.request_close(t, window, cx);
                }
            }
            action_id::TAB_NEXT | action_id::TAB_PREV => {
                // From the palette nobody holds Ctrl: one step, then the walk is over.
                let dir = if id == action_id::TAB_NEXT { 1 } else { -1 };
                self.mru_step(dir, window, cx);
                self.end_mru_walk();
            }
            action_id::TAB_ORDER_NEXT => self.cycle_tab(1, window, cx),
            action_id::TAB_ORDER_PREV => self.cycle_tab(-1, window, cx),
            action_id::TAB_PIN => self.pin_active(cx),
            action_id::TAB_CLOSE_OTHERS => {
                self.close_scope_of_active(crate::tab_state::CloseScope::Others, window, cx)
            }
            action_id::TAB_CLOSE_RIGHT => {
                self.close_scope_of_active(crate::tab_state::CloseScope::Right, window, cx)
            }
            action_id::TAB_CLOSE_PROJECT => {
                self.close_scope_of_active(crate::tab_state::CloseScope::Project, window, cx)
            }
            action_id::TAB_LIST => self.show_all_tabs(window, cx),
            action_id::TAB_RENAME => self.begin_rename_active(window, cx),
            action_id::CHAT_DOCK_RIGHT => self.dock_active_chat(dock::DockPlace::Right, window, cx),
            action_id::CHAT_DOCK_BOTTOM => {
                self.dock_active_chat(dock::DockPlace::Bottom, window, cx)
            }
            action_id::CHAT_UNDOCK => self.undock_chat(true, window, cx),
            action_id::LAYOUT_TOGGLE => {
                if self.config.panel_enabled(panel_ids::LAYOUT) {
                    self.toggle_layout_panel(window, cx);
                }
            }
            action_id::THEME_TOGGLE => self.toggle_theme(&ToggleTheme, window, cx),
            id if id.starts_with(action_id::FILE_PREFIX) => self.run_active_file_action(id, cx),
            action_id::FULLSCREEN => window.toggle_fullscreen(),
            action_id::REVIEW_OPEN => {
                if self.config.panel_enabled(panel_ids::REVIEW) {
                    self.open_review(window, cx);
                }
            }
            action_id::ATTENTION_NEXT => {
                if self.config.panel_enabled(panel_ids::ATTENTION) {
                    self.next_attention(cx);
                }
            }
            action_id::SETTINGS_OPEN => self.open_settings(window, cx),
            action_id::DRONTE_FOCUS => self.dronte_focus_app(cx),
            action_id::CLAUDE_ACCOUNT_NEXT => self.cycle_claude_account(cx),
            action_id::SIDEBAR_TOGGLE => self.toggle_sidebar_collapsed(cx),
            action_id::AGENTMAP_OPEN => {
                if self.config.panel_enabled(panel_ids::AGENTMAP) {
                    self.open_agentmap_from_palette(cx);
                }
            }
            action_id::AGENTMAP_CLEANUP => {
                if self.config.panel_enabled(panel_ids::AGENTMAP) {
                    self.agentmap_cleanup(cx);
                }
            }
            action_id::TEAM_SEND => self.ask_team_picker(window, cx),
            action_id::SCHEDULE_TERMINAL => self.open_schedule_terminal(window, cx),
            action_id::SCHEDULE_LIST => self.open_schedule_list(window, cx),
            action_id::HISTORY_OPEN | action_id::TERMINAL_RECENT => {
                self.open_history_browser(window, cx)
            }
            action_id::GIT_HISTORY => {
                if self.config.panel_enabled(panel_ids::GIT) {
                    self.open_git_history(cx);
                }
            }
            action_id::GIT_REPOS => {
                if self.config.panel_enabled(panel_ids::GIT) {
                    self.open_git_repos(cx);
                }
            }
            action_id::PORT_FREE => {
                if self.config.panel_enabled(panel_ids::PROCS) {
                    self.open_ports_from_palette(cx);
                }
            }
            action_id::ENV_REVIEW => {
                if self.config.panel_enabled(panel_ids::ENV) {
                    self.open_env_panel(cx);
                }
            }
            action_id::LAUNCHER_OPEN => {
                if self.config.panel_enabled(panel_ids::LAUNCHER) {
                    self.show_panel(PanelId::new(panel_ids::LAUNCHER), window, cx);
                }
            }
            action_id::LAUNCHER_PICK => {
                if self.config.panel_enabled(panel_ids::LAUNCHER) {
                    self.open_launcher_picker(window, cx);
                }
            }
            action_id::HTTP_RUN => self.open_http_from_palette(cx),
            action_id::SEARCH_PROJECT => {
                self.open_project_search(String::new(), window, cx);
            }
            other => {
                if other == ui_notes::ACTION_QUICK {
                    self.quick_note(cx);
                } else if let Some(text) = other.strip_prefix(ui_notes::CAPTURE_PREFIX) {
                    self.capture_note(text, cx);
                } else if let Some(team) =
                    other.strip_prefix(crate::app_shell::teams::TEAM_RUN_PREFIX)
                {
                    self.send_to_team(team.to_string(), cx);
                } else if let Some(id) = other.strip_prefix(action_id::LAUNCHER_RUN_PREFIX) {
                    self.run_launcher_by_id(id, window, cx);
                } else if let Some(panel) = other.strip_prefix(action_id::PANEL_PREFIX) {
                    // From the palette a panel is *shown*: if it is already open it is focused,
                    // never toggled closed.
                    self.show_panel(PanelId::new(panel), window, cx);
                } else if let Some(target) = other.strip_prefix(action_id::QUICK_OPEN_PREFIX) {
                    // Quick open (Ctrl+P): Enter opens the file in the viewer, Ctrl+Enter in the
                    // external editor. One line: the rest lives in `app_shell::quick_open`.
                    self.open_quick_open_target(target, window, cx);
                } else {
                    log::warn!("unknown palette action {other}");
                }
            }
        }
    }
}
