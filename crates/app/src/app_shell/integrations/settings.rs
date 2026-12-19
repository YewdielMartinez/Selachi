//! The settings tab and the first-run wizard: opening, mounting, their events and lifecycle.
//! Moved out of `integrations.rs`.

use super::*;
use crate::settings_tab::SettingsTab;

impl AppShell {
    // ------------------------------------------------------------------------------------
    // Settings and the first-run wizard
    // ------------------------------------------------------------------------------------

    /// Opens the settings tab (creating the view the first time), or brings it forward.
    /// "Administrar cuentas…" of the status bar pill: Ajustes on the Agentes page.
    pub(in crate::app_shell) fn manage_claude_accounts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings(window, cx);
        if let Some(view) = self.settings_view() {
            view.update(cx, |v, cx| v.set_section(ui_settings::Section::Agents, cx));
        }
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modes.onboarding.is_some() {
            return;
        }
        let existing = self
            .tabs
            .iter()
            .find(|t| t.handle.downcast::<SettingsTab>().is_some())
            .map(|t| t.handle.id());
        if let Some(id) = existing {
            self.select_tab(id, window, cx);
            return;
        }
        let view = self.ensure_settings(window, cx);
        // The settings live in the main zone: they get that zone's real width class.
        let class = self.main_class();
        self.host.main_class = class;
        let ctx = self.main_ctx(class, cx);
        let Some(provider) = cx
            .try_global::<PanelRegistry>()
            .and_then(|r| r.get(&PanelId::new(ui_settings::PANEL_ID)))
        else {
            return;
        };
        let content = provider.build(ctx, window, cx);
        let entity = cx.new(|_| SettingsTab::new(view, content));
        let handle = TabHandle::new(entity);
        let id = handle.id();
        self.push_tab(handle, Vec::new(), cx);
        self.show_new_tab(id, window, cx);
    }

    /// Mounts the settings: its view, the `settings` panel provider and the event wiring.
    pub(super) fn ensure_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ui_settings::SettingsView> {
        if let Some(v) = self.settings_view() {
            return v;
        }
        let path = store::paths::config_path().unwrap_or_default();
        let mut options = ui_settings::SettingsOptions::new(path, env!("CARGO_PKG_VERSION"));
        options.build_date = Some(env!("SELACHI_BUILD_DATE").into());
        options.ui_lib = Some(env!("SELACHI_UI_LIB").into());
        // "Registrar en Claude Code / Antigravity" points the MCP clients at the CLI next to us.
        options.agent_exe = crate::cli::agent_exe().ok().filter(|p| p.is_file());
        // Ajustes › Skills: the current project and the user's Claude folder.
        options.project_root = self
            .active_info(cx)
            .and_then(|i| i.project_root.or(i.cwd))
            .or_else(|| self.active_cwd(cx));
        options.claude_dir = agents_driver::claude_account::default_config_dir();
        let view = ui_settings::settings_view((*self.config).clone(), self.theme, options, cx);
        let status = self.update_status_for_settings(cx);
        view.update(cx, |s, cx| s.set_update_status(status, cx));
        // the starter roles and teams of Agentes -> Equipos, as the harness renders them
        view.update(cx, |s, cx| {
            s.set_team_starters(crate::app_shell::teams::team_starters(), cx)
        });
        let provider = ui_settings::SettingsPanelProvider::new(view.clone());
        cx.update_global::<PanelRegistry, _>(|registry, _| registry.register(provider));
        let sub = cx.subscribe_in(
            &view,
            window,
            |this, _, ev: &ui_settings::SettingsEvent, window, cx| {
                this.on_settings_event(ev.clone(), window, cx);
            },
        );
        self.modes.settings = Some((view.clone(), sub));
        view
    }

    fn on_settings_event(
        &mut self,
        event: ui_settings::SettingsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ui_settings::SettingsEvent as E;
        match event {
            E::ConfigChanged(config) => self.adopt_config(config, cx),
            E::OpenLayoutPanel => {
                if self.layout_panel.is_none() {
                    self.toggle_layout_panel(window, cx);
                }
            }
            E::RerunOnboarding => self.start_onboarding(window, cx),
            E::LoginClaudeAccount { id } => self.login_claude_account(&id, window, cx),
            E::PluginInstalled { id, restart } => {
                let tail = if restart {
                    " (se activa al reiniciar)"
                } else {
                    ""
                };
                self.show_hint(Hint::text(format!("Plugin {id} instalado{tail}")), cx);
            }
            E::PluginRemoved { id, restart } => {
                let tail = if restart {
                    " (se quita al reiniciar)"
                } else {
                    ""
                };
                self.show_hint(Hint::text(format!("Plugin {id} quitado{tail}")), cx);
            }
            E::SaveFailed(msg) => self.show_hint(
                Hint::text(format!("No se pudo guardar config.toml: {msg}")),
                cx,
            ),
            E::CheckUpdates => self.check_updates_now(cx),
            E::InstallUpdate => self.install_update_now(cx),
            E::RestartRequested => self.restart_now(cx),
            E::OpenFile(path) => self.open_viewer_as(path, None, false, None, true, window, cx),
            E::InstallProfiles { pack } => self.install_profile_pack(pack, cx),
            E::Saved | E::InstallGrammar { .. } => {}
        }
    }

    /// Ajustes › Perfiles › «Instalar perfiles…»: the starters of `pack` that are missing from the
    /// global profiles folder (an existing file is never overwritten), off the UI thread.
    fn install_profile_pack(&mut self, pack: String, cx: &mut Context<Self>) {
        use agent_harness::profiles::templates::{Pack, install_missing};
        let Some(dir) = crate::app_shell::delegation::data_dir() else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            let pack = Pack::parse(&pack)?;
            install_missing(&store::paths::agent_profiles_dir_in(&dir), pack)
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |shell, cx| {
                let text = match res {
                    Ok(0) => "Esos perfiles ya estaban instalados".to_string(),
                    Ok(n) => format!(
                        "{n} perfil{} instalado{}",
                        if n == 1 { "" } else { "es" },
                        if n == 1 { "" } else { "s" }
                    ),
                    Err(e) => format!("No se pudieron instalar los perfiles: {e}"),
                };
                if let Some(view) = shell.modes.settings.as_ref().map(|(v, _)| v.clone()) {
                    view.update(cx, |s, cx| s.reload_profiles(cx));
                }
                shell.show_hint(Hint::text(text), cx);
            })
            .ok();
        })
        .detach();
    }

    /// "Reiniciar ahora" (Ajustes › Complementos › Paneles): close and start Selachi again so the
    /// registry and the services match the new `[panels] disabled`. The child waits briefly for
    /// this process to release the single-instance pipe.
    fn restart_now(&mut self, cx: &mut Context<Self>) {
        match std::env::current_exe() {
            Ok(exe) => {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    if let Err(e) = std::process::Command::new(&exe).spawn() {
                        log::warn!("could not restart Selachi: {e}");
                    }
                });
                cx.quit();
            }
            Err(e) => self.show_hint(Hint::text(format!("No se pudo reiniciar Selachi: {e}")), cx),
        }
    }

    /// Shows the wizard instead of the shell (first run, or "Volver a configurar").
    pub(in crate::app_shell) fn start_onboarding(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modes.onboarding.is_some() {
            return;
        }
        let db = self.session.read(cx).db().cloned();
        let view = ui_onboarding::onboarding((*self.config).clone(), db, self.theme, cx);
        let sub = cx.subscribe_in(
            &view,
            window,
            |this, _, ev: &ui_onboarding::OnboardingEvent, window, cx| {
                this.on_onboarding_event(ev.clone(), window, cx);
            },
        );
        view.read(cx).focus(window);
        self.modes.onboarding = Some((view, sub));
        self.refresh(cx);
    }

    fn on_onboarding_event(
        &mut self,
        event: ui_onboarding::OnboardingEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ui_onboarding::OnboardingEvent as E;
        match event {
            E::Finished { config, .. } => {
                self.end_onboarding(window, cx);
                // The wizard already saved config.toml; adopt it ("Sistema" follows the OS).
                self.adopt_config(Arc::new(config.clone()), cx);
                self.set_theme(theme_for(&config, cx.window_appearance()), cx);
                if let Some(settings) = self.settings_view() {
                    settings.update(cx, |s, cx| s.set_config(config, cx));
                }
                self.load_known_projects(cx);
            }
            E::Skipped => self.end_onboarding(window, cx),
            E::OpenLoginTerminal { command, .. } => {
                let cwd = self.active_cwd(cx);
                self.open_tab(cwd, window, cx);
                self.type_in_active(&command, true, cx);
            }
            // A live preview: the window follows the choice, the config is untouched.
            E::ThemePreview(mode) => self.set_theme(themed(mode, &self.config), cx),
        }
    }

    fn end_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.modes.onboarding = None;
        if let Some(slot) = self.active_id().and_then(|id| self.slot(id)) {
            slot.handle.focus(window, cx);
        }
        self.refresh(cx);
    }
}
