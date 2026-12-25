//! `SettingsView`: the settings screen (section list on the left, content on the right).
//!
//! The view owns a working copy of `store::Config`. Every control edits that copy through [`SettingsView::edit`]:
//! the candidate is validated with `Config::validate()`, an invalid value is *not* applied and
//! shows an inline error, a valid one is applied at once (`SettingsEvent::ConfigChanged`, so the
//! app reacts live) and written to `config.toml` after 400 ms of quiet, one write in flight at a
//! time (`SaveGate`). A hot reload (`set_config`) is merged three-way so it never clobbers an
//! edit in progress.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, ScrollHandle,
    Subscription, Task, actions, point, px,
};
use store::Config;
use theme::Theme;
use ui_kit::{Icon, Select, TextField, TextFieldEvent};
use viewer_svc::grammars::GrammarRegistry;

use crate::agents::AgentsState;
use crate::keys::{self, KeyAction};
use crate::net::{Fetcher, HttpFetcher};
use crate::plugins::{PluginsEvent, PluginsModel};
use crate::registration::{CommandRunner, McpTarget, RegPhase, SystemRunner};
use crate::save::{SAVE_DEBOUNCE, SaveGate, merge_external};
use crate::validate::{self, FieldError, first_error};

actions!(ui_settings, [FocusNextField, FocusPrevField]);

/// Key context of the view root.
pub(crate) const CONTEXT: &str = "SettingsView";

/// The sections of the left list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    General,
    Appearance,
    Design,
    Terminal,
    Agents,
    Skills,
    Taste,
    Git,
    Processes,
    Plugins,
    Keyboard,
    About,
}

impl Section {
    pub const ALL: [Section; 12] = [
        Section::General,
        Section::Appearance,
        Section::Design,
        Section::Terminal,
        Section::Agents,
        Section::Skills,
        Section::Taste,
        Section::Git,
        Section::Processes,
        Section::Plugins,
        Section::Keyboard,
        Section::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Appearance => "Apariencia",
            Section::Design => "Diseño",
            Section::Terminal => "Terminal",
            Section::Agents => "Agentes",
            Section::Skills => "Skills",
            Section::Taste => "Taste",
            Section::Git => "Git",
            Section::Processes => "Procesos",
            Section::Plugins => "Complementos",
            Section::Keyboard => "Teclado",
            Section::About => "Acerca de",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Section::General => "Idioma, sesión, cierre, integraciones y actualizaciones.",
            Section::Appearance => "Temas, acento, tipografía y densidad.",
            Section::Design => "Presets, pestañas, barra lateral, paneles y zonas.",
            Section::Terminal => "Shell, perfiles, cursor y completado.",
            Section::Agents => "CLI detectados, permisos, uso y delegación.",
            Section::Skills => "Qué skills ve el agente y cuáles están activas.",
            Section::Taste => "Tus preferencias para los agentes: qué se envía y a qué proyectos.",
            Section::Git => "Confirmaciones, editor externo y estado del PR.",
            Section::Processes => "Qué pasa con los procesos de un hilo al cerrarlo.",
            Section::Plugins => "Paneles opcionales y resaltado de código.",
            Section::Keyboard => "Atajos y conflictos.",
            Section::About => "Versión, carpetas y primer arranque.",
        }
    }

    /// Icon of the list item.
    pub fn icon(self) -> Icon {
        match self {
            Section::General => Icon::Settings,
            Section::Appearance => Icon::Appearance,
            Section::Design => Icon::Layout,
            Section::Terminal => Icon::Terminal,
            Section::Agents => Icon::Agents,
            Section::Skills => Icon::Sparkle,
            Section::Taste => Icon::Heart,
            Section::Git => Icon::GitBranch,
            Section::Processes => Icon::Procs,
            Section::Plugins => Icon::Plugin,
            Section::Keyboard => Icon::Keyboard,
            Section::About => Icon::Info,
        }
    }
}

/// The two pages of Agentes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentsTab {
    /// CLIs, permissions, usage and Delegación.
    General,
    /// Subagent profiles.
    Profiles,
    /// Teams of specialised agents (roles and teams, ola 11).
    Teams,
}

/// What the host tells the view about updates (the settings row shows it).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateStatus {
    /// "Estás al día · versión 0.1.0", "Actualización 0.2.0 lista"...
    pub text: String,
    /// A check or a download is running.
    pub busy: bool,
    /// A verified update waits for "Reiniciar y actualizar".
    pub ready: bool,
}

/// What the host gives the view at creation.
#[derive(Clone)]
pub struct SettingsOptions {
    /// `config.toml`: where edits are written.
    pub config_path: PathBuf,
    /// App version shown in "Acerca de".
    pub version: String,
    /// Build date of this version (`YYYY-MM-DD`), shown next to it.
    pub build_date: Option<String>,
    /// UI library version (motion-kit-gpui), shown in "Acerca de".
    pub ui_lib: Option<String>,
    /// Current project root: `.claude/skills` and `.claude/settings.local.json` (Ajustes › Skills).
    pub project_root: Option<PathBuf>,
    /// Claude's user config folder (`~/.claude`), for user/plugin skills and `settings.json`.
    /// `None` uses `~/.claude` from the home directory when the Skills section is opened.
    pub claude_dir: Option<PathBuf>,
    /// Folder of the user's taste files (`taste.md`, `taste.json`). `None` is `~/.selachi`.
    pub taste_dir: Option<PathBuf>,
    /// Plugin registry (default: the process-wide one, else `<data dir>/plugins/grammars`).
    pub registry: Option<Arc<GrammarRegistry>>,
    /// HTTP client for the plugin index and archives (default: [`HttpFetcher`], https only).
    pub fetcher: Option<Arc<dyn Fetcher>>,
    /// Rebindable actions (default: [`keys::default_catalog`]).
    pub key_catalog: Option<Vec<KeyAction>>,
    /// `selachi-agent.exe` (what "Registrar en Claude Code / Antigravity" points the MCP client at).
    /// `None` disables those buttons.
    pub agent_exe: Option<PathBuf>,
    /// Runs the registration command (default: the real clients). Tests give a fake: nothing runs
    /// until the user confirms.
    pub runner: Option<Arc<dyn CommandRunner>>,
}

impl SettingsOptions {
    pub fn new(config_path: impl Into<PathBuf>, version: impl Into<String>) -> Self {
        Self {
            config_path: config_path.into(),
            version: version.into(),
            build_date: None,
            ui_lib: None,
            project_root: None,
            claude_dir: None,
            taste_dir: None,
            registry: None,
            fetcher: None,
            key_catalog: None,
            agent_exe: None,
            runner: None,
        }
    }
}

/// What the view tells the host (and, for `InstallGrammar`, what the host can tell the view).
#[derive(Clone, Debug)]
pub enum SettingsEvent {
    /// A valid edit was applied (before it is saved): apply theme, accent, fonts... live.
    ConfigChanged(Arc<Config>),
    /// The debounced write finished.
    Saved,
    /// The write failed (message). The edit stays in memory and is retried on the next edit.
    SaveFailed(String),
    /// "Más opciones de layout": open the layout panel.
    OpenLayoutPanel,
    /// "Volver a configurar": run the first-start wizard again.
    RerunOnboarding,
    /// "Iniciar sesión" of a Claude account (Agentes): the host opens a terminal on its folder.
    LoginClaudeAccount { id: String },
    /// Deep link from the viewer's banner (`ViewerEvent::InstallGrammar`): show Plugins with `id`
    /// highlighted and its install confirmation open. Nothing is installed without a click.
    InstallGrammar { id: String },
    /// A plugin was installed or updated (`restart`: it takes effect after restarting).
    PluginInstalled { id: String, restart: bool },
    /// A plugin was removed (`restart`: it is deleted at the next start).
    PluginRemoved { id: String, restart: bool },
    /// "Buscar ahora" (General > Actualizaciones): the host looks for an update and answers with
    /// [`SettingsView::set_update_status`].
    CheckUpdates,
    /// "Reiniciar y actualizar" (General > Actualizaciones): the host installs the ready update.
    InstallUpdate,
    /// "Reiniciar ahora" (Complementos > Paneles): restart to apply a panel change.
    RestartRequested,
    /// Profiles › memoria › «Abrir»: the host opens the file in the viewer.
    OpenFile(PathBuf),
    /// Profiles › «Instalar perfiles…»: the host writes the starter pack (`principales`,
    /// `especializados`, `todos`) into the global profiles folder, never over an existing file, and
    /// then calls [`SettingsView::reload_profiles`].
    InstallProfiles { pack: String },
}

/// Pending confirmation of a plugin action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfirmKind {
    Install,
    Update,
    Remove,
}

/// A shortcut being captured.
#[derive(Clone, Debug)]
pub(crate) struct Capture {
    pub action: String,
    /// Chord that is already taken, and by whom: waiting for "Intercambiar" or "Cancelar".
    pub conflict: Option<(String, String)>,
    pub error: Option<String>,
    /// The chord was captured (the interceptor is gone); only the conflict prompt remains.
    pub captured: bool,
}

/// The profile being edited. Environment variables live in a draft (stable order while typing).
#[derive(Clone, Debug)]
pub(crate) struct ProfileEditor {
    pub index: usize,
    pub env: Vec<(String, String)>,
}

/// A drop-down of the view and what it was last synced with.
pub(crate) struct SelectSlot {
    pub entity: Entity<Select>,
    pub options: Vec<(String, String)>,
    pub _sub: Subscription,
}

pub struct SettingsView {
    pub(crate) theme: Theme,
    pub(crate) cfg: Config,
    /// Last config known to be on disk (base of the three-way merge).
    base: Config,
    pub(crate) path: PathBuf,
    pub(crate) version: String,
    pub(crate) build_date: Option<String>,
    pub(crate) ui_lib: Option<String>,
    pub(crate) skills: crate::skills_ui::SkillsState,
    pub(crate) taste: crate::taste_ui::TasteState,
    pub(crate) section: Section,
    gate: SaveGate,
    save_task: Option<Task<()>>,
    touched: bool,
    save_error: Option<String>,
    pub(crate) scroll: ScrollHandle,
    pub(crate) fields: HashMap<String, Entity<TextField>>,
    pub(crate) field_subs: HashMap<String, Subscription>,
    pub(crate) errors: HashMap<String, String>,
    /// Drop-downs by their stable id (created on first use, re-synced every render).
    pub(crate) selects: HashMap<&'static str, SelectSlot>,
    pub(crate) profile_editor: Option<ProfileEditor>,
    pub(crate) plugins: Entity<PluginsModel>,
    /// The embedded layout panel (created the first time Diseño is shown).
    pub(crate) layout_panel: Option<Entity<ui_layout::LayoutPanel>>,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) plugin_focus: Option<String>,
    pub(crate) confirm: Option<(String, ConfirmKind)>,
    pub(crate) agents: AgentsState,
    pub(crate) agents_task: Option<Task<()>>,
    /// Pending CLI updates (cached check, running update, last output).
    pub(crate) updates: crate::updates_ui::UpdatesState,
    /// Agentes: the detected-CLI page or the profile editor.
    pub(crate) agents_tab: AgentsTab,
    pub(crate) profiles: Option<Entity<crate::profiles_ui::ProfilesEditor>>,
    pub(crate) teams: Option<Entity<crate::teams_ui::TeamsEditor>>,
    /// The starter roles and teams the host rendered (shown by the editor's «Plantillas iniciales»).
    pub(crate) team_starters: Vec<crate::teams_ui::Starter>,
    pub(crate) catalog: Vec<KeyAction>,
    pub(crate) capture: Option<Capture>,
    pub(crate) capture_sub: Option<Subscription>,
    pub(crate) width_hint: Option<f32>,
    /// Rows put their control under the text (set while rendering; `input` needs it).
    pub(crate) rows_stacked: bool,
    /// `selachi-agent.exe` for the register buttons.
    pub(crate) agent_exe: Option<PathBuf>,
    pub(crate) runner: Arc<dyn CommandRunner>,
    /// The register dialog that is open (or running) and the last result of each client.
    pub(crate) register: Option<(McpTarget, RegPhase)>,
    pub(crate) register_results: HashMap<McpTarget, Result<String, String>>,
    /// What the host says about updates (General > Actualizaciones).
    pub(crate) update_status: UpdateStatus,
    /// The zone width really measured while painting (preferred over the window width).
    pub(crate) measured: ui_kit::MeasuredWidth,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl Focusable for SettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Register the key bindings (Tab / Shift+Tab between fields, text editing). Call once at startup.
pub fn init(cx: &mut App) {
    use gpui::KeyBinding;
    cx.bind_keys([
        KeyBinding::new("tab", FocusNextField, Some(CONTEXT)),
        KeyBinding::new("shift-tab", FocusPrevField, Some(CONTEXT)),
    ]);
    ui_kit::init(cx);
    ui_layout::init(cx);
}

/// Applies `[appearance] icon_style` to the icon set every window draws with: at startup and when
/// the setting changes. The icons read the global set while they paint, so the windows are
/// refreshed; nothing happens when the set is already the one asked for.
pub fn apply_icon_style(style: store::IconStyle, cx: &mut App) {
    let set = match style {
        store::IconStyle::Pixel => ui_kit::IconSet::Pixel,
        store::IconStyle::Stroke => ui_kit::IconSet::Stroke,
    };
    if ui_kit::icon_set() != set {
        ui_kit::set_icon_set(set);
        cx.refresh_windows();
    }
}

/// Create the view as an entity.
pub fn settings_view(
    config: Config,
    theme: Theme,
    options: SettingsOptions,
    cx: &mut App,
) -> Entity<SettingsView> {
    cx.new(|cx| SettingsView::new(config, theme, options, cx))
}

impl SettingsView {
    pub fn new(
        config: Config,
        theme: Theme,
        options: SettingsOptions,
        cx: &mut Context<Self>,
    ) -> Self {
        let registry = options.registry.clone().unwrap_or_else(|| {
            viewer_svc::grammars::plugin_registry().unwrap_or_else(|| {
                let dir = options
                    .config_path
                    .parent()
                    .map(|p| p.join("plugins").join("grammars"))
                    .unwrap_or_else(|| PathBuf::from("plugins/grammars"));
                Arc::new(GrammarRegistry::new(dir))
            })
        });
        let fetcher: Arc<dyn Fetcher> = options
            .fetcher
            .clone()
            .unwrap_or_else(|| Arc::new(HttpFetcher));
        let index_url = config.plugins.effective_index_url().to_string();
        let plugins = cx.new(|_| PluginsModel::new(registry, fetcher, index_url));
        let mut subs = Vec::new();
        subs.push(cx.observe(&plugins, |_, _, cx| cx.notify()));
        subs.push(
            cx.subscribe(&plugins, |_, _, ev: &PluginsEvent, cx| match ev {
                PluginsEvent::Installed { id, restart } => {
                    cx.emit(SettingsEvent::PluginInstalled {
                        id: id.clone(),
                        restart: *restart,
                    });
                }
                PluginsEvent::Removed { id, restart } => {
                    cx.emit(SettingsEvent::PluginRemoved {
                        id: id.clone(),
                        restart: *restart,
                    });
                }
            }),
        );
        Self {
            theme,
            base: config.clone(),
            cfg: config,
            path: options.config_path,
            version: options.version,
            build_date: options.build_date,
            ui_lib: options.ui_lib,
            skills: crate::skills_ui::SkillsState::new(options.project_root, options.claude_dir),
            taste: crate::taste_ui::TasteState::new(options.taste_dir),
            section: Section::General,
            gate: SaveGate::default(),
            save_task: None,
            touched: false,
            save_error: None,
            scroll: ScrollHandle::new(),
            fields: HashMap::new(),
            field_subs: HashMap::new(),
            errors: HashMap::new(),
            selects: HashMap::new(),
            profile_editor: None,
            plugins,
            layout_panel: None,
            cwd: None,
            plugin_focus: None,
            confirm: None,
            agents: AgentsState::Unknown,
            agents_task: None,
            updates: Default::default(),
            agents_tab: AgentsTab::General,
            profiles: None,
            teams: None,
            team_starters: Vec::new(),
            catalog: options.key_catalog.unwrap_or_else(keys::default_catalog),
            capture: None,
            capture_sub: None,
            width_hint: None,
            rows_stacked: false,
            agent_exe: options.agent_exe,
            runner: options.runner.unwrap_or_else(|| Arc::new(SystemRunner)),
            register: None,
            register_results: HashMap::new(),
            update_status: UpdateStatus::default(),
            measured: ui_kit::MeasuredWidth::with_breaks(&[
                crate::ui::NARROW_BELOW,
                crate::ui::STACK_BELOW,
            ]),
            focus: cx.focus_handle(),
            _subs: subs,
        }
    }

    // ----- public API -------------------------------------------------------------------------

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn section(&self) -> Section {
        self.section
    }

    /// The plugin manager (for the host: `registry`, rows, events).
    pub fn plugins(&self) -> &Entity<PluginsModel> {
        &self.plugins
    }

    /// There are edits not yet on disk (or a write is running).
    pub fn has_pending_save(&self) -> bool {
        self.gate.is_pending()
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            for f in self.fields.values() {
                f.update(cx, |f, cx| f.set_theme(theme, cx));
            }
            for slot in self.selects.values() {
                slot.entity.update(cx, |s, cx| s.set_theme(theme, cx));
            }
            if let Some(p) = &self.layout_panel {
                p.update(cx, |p, cx| p.set_theme(theme, cx));
            }
            cx.notify();
        }
    }

    /// Working directory of the active terminal: enables the "Este proyecto" scope of the embedded
    /// layout panel.
    pub fn set_cwd(&mut self, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.cwd != cwd {
            self.cwd = cwd.clone();
            if let Some(p) = &self.layout_panel {
                p.update(cx, |p, cx| p.set_cwd(cwd, cx));
            }
        }
    }

    /// Keep the embedded layout panel in step with `cfg.layout` (a no-op when equal).
    pub(crate) fn sync_layout_panel(&self, cx: &mut Context<Self>) {
        if let Some(p) = &self.layout_panel {
            let layout = self.cfg.layout.clone();
            p.update(cx, |p, cx| p.set_config(layout, cx));
        }
    }

    /// Width the view really has (the shell passes its zone width). Without it the window width
    /// decides between the section list and the top menu.
    pub fn set_width_hint(&mut self, width: Option<f32>, cx: &mut Context<Self>) {
        if self.width_hint != width {
            self.width_hint = width;
            cx.notify();
        }
    }

    /// Replace the rebindable actions (the app knows its real catalog).
    pub fn set_key_catalog(&mut self, catalog: Vec<KeyAction>, cx: &mut Context<Self>) {
        self.catalog = catalog;
        cx.notify();
    }

    pub fn set_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if self.section != section {
            self.section = section;
            self.close_selects(cx);
            self.confirm = None;
            self.cancel_capture();
            self.scroll.set_offset(point(px(0.0), px(0.0)));
        }
        match section {
            Section::Plugins => self.plugins.update(cx, |m, cx| m.ensure_index(cx)),
            Section::Agents => self.ensure_agents(false, cx),
            Section::Skills => self.ensure_skills(cx),
            Section::Taste => self.ensure_taste(cx),
            _ => {}
        }
        cx.notify();
    }

    /// Scroll the content column to its end (screenshots, deep links to the last blocks).
    pub fn scroll_to_end(&self) {
        self.scroll.scroll_to_bottom();
    }

    /// Deep link: show Plugins with `id` highlighted and its confirmation open.
    pub fn open_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        self.set_section(Section::Plugins, cx);
        self.plugin_focus = Some(id.to_string());
        let installed = self
            .plugins
            .read(cx)
            .rows()
            .iter()
            .any(|r| r.id == id && !r.can_install());
        // The confirmation needs the index (size and version), so it opens once the row is
        // installable; until the index arrives the row is simply highlighted.
        self.confirm = (!installed).then(|| (id.to_string(), ConfirmKind::Install));
        cx.notify();
    }

    /// Handle the commands the host can send (`InstallGrammar`); other variants are outputs.
    pub fn handle(&mut self, event: &SettingsEvent, cx: &mut Context<Self>) {
        if let SettingsEvent::InstallGrammar { id } = event {
            self.open_plugin(id, cx);
        }
    }

    /// A hot reload of `config.toml` (from `ConfigWatcher`). Merged three-way: what the user is
    /// editing wins, everything else follows the file. The echo of our own save changes nothing.
    pub fn set_config(&mut self, config: Config, cx: &mut Context<Self>) {
        let before = self.cfg.clone();
        let merged = merge_external(&self.base, &self.cfg, &config);
        let old_url = self.cfg.plugins.effective_index_url().to_string();
        self.base = config;
        self.cfg = merged;
        if self.cfg != self.base && !self.gate.is_pending() {
            // Edits that never reached the disk (a failed save): try again.
            self.touch_save(cx);
        }
        if self.cfg != before {
            self.sync_fields(&before, cx);
            self.sync_index_url(&old_url, cx);
            self.sync_layout_panel(cx);
            self.errors.clear();
            cx.notify();
        }
    }

    /// Write pending edits now, on the calling thread (closing the window).
    pub fn flush(&mut self) {
        if self.gate.force() {
            let result = self.cfg.save_to(&self.path).map_err(|e| e.to_string());
            self.gate.finish();
            match result {
                Ok(()) => {
                    self.base = self.cfg.clone();
                    self.save_error = None;
                }
                Err(e) => self.save_error = Some(e),
            }
        }
    }

    // ----- editing ----------------------------------------------------------------------------

    /// Apply `f` to a copy of the config; adopt it if it is valid (and different).
    pub(crate) fn edit(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Config),
    ) -> Result<(), FieldError> {
        let mut candidate = self.cfg.clone();
        f(&mut candidate);
        if candidate == self.cfg {
            return Ok(());
        }
        if let Some(e) = first_error(&candidate) {
            return Err(e);
        }
        let old_url = self.cfg.plugins.effective_index_url().to_string();
        self.cfg = candidate;
        self.sync_index_url(&old_url, cx);
        self.sync_layout_panel(cx);
        cx.emit(SettingsEvent::ConfigChanged(Arc::new(self.cfg.clone())));
        self.touch_save(cx);
        cx.notify();
        Ok(())
    }

    /// [`edit`](Self::edit) for controls that cannot produce an invalid value.
    pub(crate) fn edit_cfg(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Config)) {
        if let Err(e) = self.edit(cx, f) {
            self.errors.insert(validate::row_key(&e.field), e.message);
            cx.notify();
        }
    }

    /// [`edit`](Self::edit) for a text field: a valid value clears the error of `key`; a store
    /// error is shown on the row of the field it names (`key` itself when it is that field).
    pub(crate) fn edit_field(
        &mut self,
        key: &str,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Config),
    ) {
        match self.edit(cx, f) {
            Ok(()) => {
                self.errors.remove(key);
            }
            Err(e) => {
                self.errors.insert(validate::row_key(&e.field), e.message);
            }
        }
        self.sync_invalid(cx);
        cx.notify();
    }

    /// The plugin manager follows `[plugins] index_url`.
    fn sync_index_url(&mut self, old: &str, cx: &mut Context<Self>) {
        let url = self.cfg.plugins.effective_index_url().to_string();
        if url != old {
            self.plugins.update(cx, |m, cx| m.set_index_url(url, cx));
            if self.section == Section::Plugins {
                self.plugins.update(cx, |m, cx| m.ensure_index(cx));
            }
        }
    }

    fn touch_save(&mut self, cx: &mut Context<Self>) {
        self.touched = true;
        let generation = self.gate.touch();
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |s, cx| s.on_save_timer(generation, cx));
        }));
        cx.notify();
    }

    fn on_save_timer(&mut self, generation: u64, cx: &mut Context<Self>) {
        if self.gate.fire(generation) {
            self.start_write(cx);
        }
        cx.notify();
    }

    fn start_write(&mut self, cx: &mut Context<Self>) {
        let cfg = self.cfg.clone();
        let path = self.path.clone();
        cx.spawn(async move |this, cx| {
            let (c, p) = (cfg.clone(), path);
            let result = cx
                .background_executor()
                .spawn(async move { c.save_to(&p).map_err(|e| e.to_string()) })
                .await;
            let _ = this.update(cx, |s, cx| s.write_done(cfg, result, cx));
        })
        .detach();
        cx.notify();
    }

    fn write_done(&mut self, cfg: Config, result: Result<(), String>, cx: &mut Context<Self>) {
        match result {
            Ok(()) => {
                self.base = cfg;
                self.save_error = None;
                cx.emit(SettingsEvent::Saved);
            }
            Err(e) => {
                self.save_error = Some(e.clone());
                cx.emit(SettingsEvent::SaveFailed(e));
            }
        }
        if self.gate.finish() {
            self.start_write(cx);
        }
        cx.notify();
    }

    // ----- small accessors used by the renderers -----------------------------------------------

    pub(crate) fn save_error_text(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    /// Footer text of the section list.
    pub(crate) fn save_label(&self) -> &'static str {
        if !self.touched {
            "Los cambios se guardan solos"
        } else if self.gate.in_flight() {
            "Guardando…"
        } else if self.gate.is_dirty() {
            "Cambios sin guardar"
        } else {
            "Guardado"
        }
    }

    pub(crate) fn field_subs_retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.field_subs.retain(|k, _| keep(k));
    }

    /// The host's answer to [`SettingsEvent::CheckUpdates`] (and every later change of the update
    /// state).
    pub fn set_update_status(&mut self, status: UpdateStatus, cx: &mut Context<Self>) {
        if self.update_status != status {
            self.update_status = status;
            cx.notify();
        }
    }

    pub(crate) fn focus_handle_ref(&self) -> FocusHandle {
        self.focus.clone()
    }

    // ----- text fields ------------------------------------------------------------------------

    /// The config-derived text of a plain field (`None` for profile fields).
    pub(crate) fn field_value(&self, key: &str) -> Option<String> {
        config_field_value(&self.cfg, key).or_else(|| {
            crate::accounts_ui::account_field_value(&self.cfg.agents.claude_accounts, key)
        })
    }

    /// After an external config change: refresh the fields whose value moved, drop profile fields.
    fn sync_fields(&mut self, before: &Config, cx: &mut Context<Self>) {
        for key in [
            "ui_font",
            "mono_font",
            "accent_hex",
            "scrollback",
            "accept_word_key",
            "external_editor",
            "index_url",
            "dronte_path",
            "quetzal_path",
            "deleg_concurrent",
            "deleg_timeout",
            "deleg_budget",
            "deleg_weekly",
            "deleg_approval",
        ] {
            let (o, n) = (config_field_value(before, key), self.field_value(key));
            if o != n
                && let (Some(f), Some(v)) = (self.fields.get(key), n)
            {
                f.update(cx, |f, cx| f.set_text(&v, cx));
            }
        }
        let ids = |c: &Config| -> Vec<String> {
            c.agents
                .claude_accounts
                .iter()
                .map(|a| a.id.clone())
                .collect()
        };
        if ids(before) != ids(&self.cfg) {
            self.fields.retain(|k, _| !k.starts_with("acct."));
            self.field_subs.retain(|k, _| !k.starts_with("acct."));
        }
        if before.profiles != self.cfg.profiles {
            self.fields.retain(|k, _| !k.starts_with("profile."));
            self.field_subs.retain(|k, _| !k.starts_with("profile."));
            self.profile_editor = None;
        }
    }

    /// The text field `key`, created (with `initial`) on first use.
    pub(crate) fn field(
        &mut self,
        key: &str,
        initial: impl FnOnce(&Self) -> String,
        placeholder: &str,
        mono: bool,
        cx: &mut Context<Self>,
    ) -> Entity<TextField> {
        if let Some(f) = self.fields.get(key) {
            return f.clone();
        }
        let text = initial(self);
        let theme = self.theme;
        let placeholder = placeholder.to_string();
        let f = cx.new(|cx| {
            TextField::new(theme, cx)
                .placeholder(placeholder)
                .with_text(&text)
                .monospace(mono)
        });
        let this_key = key.to_string();
        let sub = cx.subscribe(&f, move |this, _, ev: &TextFieldEvent, cx| {
            let late = crate::fields::commits_on_leave(&this_key);
            match ev {
                // Numbers, URLs and colours apply on Enter or when the field loses focus.
                TextFieldEvent::Changed if !late => this.on_field_change(&this_key, cx),
                TextFieldEvent::Submit | TextFieldEvent::Blur if late => {
                    this.on_field_change(&this_key, cx)
                }
                TextFieldEvent::Submit if this_key == crate::delegation_ui::EXTRA_AGENT_FIELD => {
                    this.add_extra_agent(cx)
                }
                TextFieldEvent::Submit if this_key == crate::accounts_ui::ACCOUNT_ADD_FIELD => {
                    this.add_claude_account(cx)
                }
                _ => {}
            }
        });
        self.field_subs.insert(key.to_string(), sub);
        self.fields.insert(key.to_string(), f.clone());
        f
    }

    /// Mark fields with an error in red.
    pub(crate) fn sync_invalid(&mut self, cx: &mut Context<Self>) {
        for (k, f) in &self.fields {
            let message = self.errors.get(k).cloned();
            f.update(cx, |f, cx| apply_error(f, k, message, cx));
        }
    }

    /// Text of field `key` as typed.
    pub(crate) fn field_text(&self, key: &str, cx: &App) -> String {
        self.fields
            .get(key)
            .map(|f| f.read(cx).text().to_string())
            .unwrap_or_default()
    }

    fn on_field_change(&mut self, key: &str, cx: &mut Context<Self>) {
        let text = self.field_text(key, cx);
        crate::fields::apply(self, key, &text, cx);
    }
}

/// Fields whose row already prints their error (under the row's text): the field itself only
/// paints the red border, so the message is not shown twice.
fn row_shows_error(key: &str) -> bool {
    key.starts_with("deleg_") || matches!(key, "scrollback" | "accept_word_key")
}

/// Shows `message` on a field: as a line under it, or (when its row prints it) as a red border.
pub(crate) fn apply_error(
    field: &mut TextField,
    key: &str,
    message: Option<String>,
    cx: &mut Context<TextField>,
) {
    if row_shows_error(key) {
        field.set_invalid(message.is_some(), cx);
        field.set_error(None::<String>, cx);
    } else {
        field.set_invalid(false, cx);
        field.set_error(message, cx);
    }
}

/// Text of a plain field as derived from the config (see [`SettingsView::field_value`]).
pub(crate) fn config_field_value(cfg: &Config, key: &str) -> Option<String> {
    let a = &cfg.appearance;
    Some(match key {
        "ui_font" => a.ui_font.clone(),
        "mono_font" => a.mono_font.clone(),
        "accent_hex" => a.accent.clone(),
        "scrollback" => cfg.terminal.scrollback.to_string(),
        "accept_word_key" => cfg.terminal.completion.accept_word_key.clone(),
        "external_editor" => cfg.git.external_editor.clone(),
        "index_url" => cfg.plugins.index_url.clone(),
        "dronte_path" => cfg.dronte.path.clone().unwrap_or_default(),
        "quetzal_path" => cfg.quetzal.path.clone().unwrap_or_default(),
        "deleg_concurrent" => cfg.delegation.max_concurrent.to_string(),
        "deleg_timeout" => crate::delegation_ui::minutes_text(cfg.delegation.timeout_secs),
        "deleg_budget" => cfg.delegation.daily_token_budget.to_string(),
        "deleg_weekly" => crate::ui::decimal(cfg.delegation.weekly_usage_threshold_percent, 0),
        "deleg_approval" => cfg.delegation.approval_timeout_secs.to_string(),
        _ => return None,
    })
}

impl SettingsView {
    /// Shows Agentes on its page of subagent profiles (or back on the general one).
    pub fn set_agents_tab(&mut self, tab: AgentsTab, cx: &mut Context<Self>) {
        self.set_section(Section::Agents, cx);
        if self.agents_tab != tab {
            self.agents_tab = tab;
            cx.notify();
        }
    }

    /// The profile editor, created the first time it is needed.
    pub fn profile_editor(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<crate::profiles_ui::ProfilesEditor> {
        if let Some(p) = &self.profiles {
            return p.clone();
        }
        let data_dir = self
            .path
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_default();
        let theme = self.theme;
        let editor = cx.new(|cx| crate::profiles_ui::ProfilesEditor::new(theme, data_dir, cx));
        // The editor runs nothing itself: what needs the host goes out as a settings event.
        self._subs
            .push(cx.subscribe(&editor, |_, _, ev, cx| match ev {
                crate::profiles_ui::ProfilesEvent::OpenFile(path) => {
                    cx.emit(SettingsEvent::OpenFile(path.clone()));
                }
                crate::profiles_ui::ProfilesEvent::InstallProfiles(pack) => {
                    cx.emit(SettingsEvent::InstallProfiles { pack: pack.clone() });
                }
                _ => {}
            }));
        self.profiles = Some(editor.clone());
        editor
    }

    /// The editor of roles and teams, created the first time it is needed.
    pub fn teams_editor(&mut self, cx: &mut Context<Self>) -> Entity<crate::teams_ui::TeamsEditor> {
        if let Some(t) = &self.teams {
            return t.clone();
        }
        let data_dir = self
            .path
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_default();
        let theme = self.theme;
        let starters = self.team_starters.clone();
        let editor = cx.new(|cx| {
            let mut e = crate::teams_ui::TeamsEditor::new(theme, data_dir, cx);
            e.set_starters(starters);
            e
        });
        self.teams = Some(editor.clone());
        editor
    }

    /// The starter roles and teams, rendered by the harness (the settings crate does not depend on it).
    pub fn set_team_starters(
        &mut self,
        starters: Vec<crate::teams_ui::Starter>,
        cx: &mut Context<Self>,
    ) {
        self.team_starters = starters.clone();
        if let Some(t) = self.teams.clone() {
            t.update(cx, |e, _| e.set_starters(starters));
        }
    }

    /// Shows Agentes -> Equipos with the team called `name` open (the chat's «Enviar al equipo…»
    /// and the demos).
    pub fn open_team(&mut self, name: &str, dry_run: bool, cx: &mut Context<Self>) {
        self.set_agents_tab(AgentsTab::Teams, cx);
        let editor = self.teams_editor(cx);
        let name = name.to_string();
        editor.update(cx, |e, cx| {
            e.reload(cx);
            e.open_team_when_loaded(&name, dry_run, cx);
        });
    }

    /// Screenshot helper (`SELACHI_DEMO=settings:teams-templates`): Agentes -> Equipos with the
    /// «Plantillas iniciales» confirmation open.
    pub fn demo_ask_starters(&mut self, cx: &mut Context<Self>) {
        self.set_agents_tab(AgentsTab::Teams, cx);
        let editor = self.teams_editor(cx);
        editor.update(cx, |e, cx| {
            e.reload(cx);
            e.ask_starters(cx);
        });
    }

    /// Rereads the profile library if the editor exists (a profile file changed on disk, e.g. the
    /// harness added a command to `allowed_commands` after «Permitir siempre en este perfil»).
    /// Nothing happens when the profile section was never opened: it loads on first use anyway.
    pub fn reload_profiles(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.profiles.clone() {
            editor.update(cx, |e, cx| e.reload(cx));
        }
    }

    /// Opens a new profile in the editor, seeded (the map's "Duplicar como perfil").
    pub fn new_profile_from(&mut self, seed: crate::profiles::Profile, cx: &mut Context<Self>) {
        self.set_agents_tab(AgentsTab::Profiles, cx);
        let editor = self.profile_editor(cx);
        editor.update(cx, |e, cx| e.start_new(Some(seed), cx));
    }
}

impl SettingsView {
    /// Screenshot helper (`SELACHI_DEMO_INVALID=1`): types text that is not a number into every
    /// numeric / colour field that is on screen and applies it, so their errors show.
    pub fn demo_invalid_values(&mut self, cx: &mut Context<Self>) {
        for key in [
            "deleg_concurrent",
            "deleg_timeout",
            "deleg_budget",
            "deleg_weekly",
            "deleg_approval",
            "scrollback",
            "accent_hex",
        ] {
            if let Some(f) = self.fields.get(key).cloned() {
                f.update(cx, |f, cx| f.set_text("abc", cx));
                self.on_field_change(key, cx);
            }
        }
    }

    /// Scrolls the content column to `y` logical pixels from the top (screenshots, deep links).
    pub fn scroll_to(&self, y: f32) {
        self.scroll.set_offset(point(px(0.0), px(-y)));
    }
}
