//! Typed view of `config.toml`. Every field has a default, so a partial (or
//! empty) file is valid. Unknown keys are ignored by serde; `unknown_keys`
//! (in the parent module) reports them as warnings and `save()` leaves them
//! untouched in the file.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// App-wide behaviour: language, close confirmation (`[general]`).
    pub general: General,
    pub appearance: Appearance,
    pub terminal: Terminal,
    /// Extra shell profiles. Empty = the app auto-detects (pwsh, powershell, cmd, WSL).
    pub profiles: Vec<Profile>,
    /// Overrides only: action name -> chord (`"ctrl+shift+t"`). The app owns the
    /// default bindings; anything listed here replaces them.
    pub keybindings: BTreeMap<String, String>,
    pub agents: Agents,
    pub git: GitConfig,
    pub processes: Processes,
    pub retention: RetentionConfig,
    /// Restauración de la sesión al arrancar (`[session]`).
    pub session: SessionConfig,
    /// Shell layout: preset, overrides, custom presets, per-project overrides
    /// (see `config/layout.rs`).
    pub layout: super::LayoutConfig,
    /// Grammar plugins (`[plugins]`).
    pub plugins: Plugins,
    /// Optional panels (`[panels]`): the ones switched off are not registered and their services
    /// are never created.
    pub panels: Panels,
    /// Delegation to other agents (`[delegation]`, PLAN section 20). `selachi-agent` reads the same
    /// section straight from the file, with the same defaults.
    pub delegation: Delegation,
    /// Subagent profiles (`[agent_profiles]`, PLAN section 21.3). Not `[profiles]`: that is the shell
    /// profile list.
    pub agent_profiles: AgentProfiles,
    /// Chat mode (`[chat]`, PLAN section 21.1): what "Ocultar secretos al copiar" does.
    pub chat: ChatConfig,
    /// Automatic updates (`[updates]`, wave 6b.2).
    pub updates: Updates,
    /// How the tabs scale with many projects and files (`[tabs]`, ola 12A).
    pub tabs: TabsConfig,
    /// Unified sidebar options (`[sidebar]`).
    pub sidebar: Sidebar,
    /// Developer aids (`[debug]`): the live performance HUD.
    pub debug: DebugConfig,
    /// Puente con Dronte (`[dronte]`): activado por defecto.
    pub dronte: DronteConfig,
    /// `[quetzal]`: Quetzal (tareas y notas).
    pub quetzal: QuetzalConfig,
}

/// `[quetzal]`: dónde está Quetzal y si su servidor MCP está activado.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuetzalConfig {
    /// «Ruta de Quetzal»: ruta al ejecutable si no está en la carpeta de instalación habitual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Interruptor de «Quetzal (tareas y notas)» en el panel MCP. Apagado por defecto.
    pub mcp_enabled: bool,
}

/// `[dronte]`: conexión con la aplicación Dronte por la tubería local.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DronteConfig {
    /// «Conexión con Dronte»: abre la tubería `\\.\pipe\selachi-bridge-<usuario>` y permite
    /// enviar SQL a Dronte. Apagado, Selachi no abre ni usa la tubería.
    pub enabled: bool,
    /// «Ruta de Dronte»: ruta al ejecutable si no está en la carpeta de instalación habitual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Interruptor de «Dronte (bases de datos)» en el panel MCP: activado, registra el servidor
    /// MCP `dronte` para los agentes. Apagado por defecto.
    pub mcp_enabled: bool,
}

impl Default for DronteConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            path: None,
            mcp_enabled: false,
        }
    }
}

/// `[debug]`: developer aids that are off unless asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DebugConfig {
    /// Paint the performance HUD (fps, frame p50/p95, jank, private RAM and the busiest views) in
    /// the bottom-right corner. Also toggled at runtime with Ctrl+Shift+Alt+P and forced on with
    /// `SELACHI_FPS=1`; off by default and free when off (no painting, no sampling, no repaints).
    pub perf_hud: bool,
}

/// `[sidebar]`: what the unified sidebar lists under each project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sidebar {
    /// List each project's launchers under its space. Off by default: the «Lanzador» panel and
    /// the palette still reach them.
    pub show_launchers: bool,
}

/// `[tabs]`: preview tabs, the per-project limit of file tabs and the grouping of the tab strip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabsConfig {
    /// A file opened with a single click is a preview tab that the next file replaces; a double
    /// click (or pinning it) keeps it.
    pub preview: bool,
    /// Most file (viewer) tabs a project keeps open; opening one more closes the least recently
    /// used file tab that is not pinned. 0 = no limit.
    pub max_file_tabs: u32,
    /// The tab strip groups the tabs by project (collapsible groups with a count) when more than
    /// one project has tabs.
    pub group_by_project: bool,
}

impl Default for TabsConfig {
    fn default() -> Self {
        Self {
            preview: true,
            max_file_tabs: 0,
            group_by_project: true,
        }
    }
}

/// `[delegation]`: what other agents may do when a session delegates to them. The defaults equal
/// the ones `agent_harness::DelegationConfig` uses when the section is missing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Delegation {
    /// Master switch.
    pub enabled: bool,
    /// Agents that may be delegated to (`claude`, `codex`, `opencode`, `gemini`, `agy`). Empty = all.
    pub allowed_agents: Vec<String>,
    /// Highest permission a delegation may have: `read_only`, `ask` or `accept_edits`.
    pub max_permission: String,
    /// Runs in flight at once (1..=16).
    pub max_concurrent: u32,
    /// Longest delegation chain: 1 = the parent delegates and the child cannot, 2 = one more hop.
    pub max_depth: u32,
    /// Default timeout of a run, in seconds.
    pub timeout_secs: u64,
    /// Billable tokens all delegations together may use per day. 0 = unlimited.
    pub daily_token_budget: u64,
    /// Refuse delegating to an agent whose weekly limit is used above this percent. 0 = never.
    pub weekly_usage_threshold_percent: f64,
    /// Seconds to wait for the user to answer a forwarded approval before denying it.
    pub approval_timeout_secs: u64,
    /// How the commands of a delegated agent are approved: `ask` (everything goes to the attention
    /// queue, the default), `allowlist` (commands matching the profile's `allowed_commands` are
    /// approved on their own) or `auto` (nothing is asked, but the fixed blocklist still denies).
    /// A profile or a single run can only lower this, never raise it.
    pub approvals: String,
    /// More agent executables to flag as "launched outside Selachi" in the process tree
    /// (`["aider", "acp:my-agent --acp"]`). Read by `agent_harness::DelegationConfig::extra_agents`
    /// and sanitized by `proc_svc::extra_agent_stems` (shells and runtimes are ignored there).
    pub extra_agents: Vec<String>,
}

/// Most entries of `[delegation] extra_agents` (the same cap as `proc_svc::MAX_EXTRA_AGENTS`).
pub const MAX_EXTRA_AGENTS: usize = 32;
/// Longest entry of `[delegation] extra_agents`, in characters.
pub const MAX_EXTRA_AGENT_CHARS: usize = 260;

/// Values of `[delegation] approvals`.
pub const APPROVAL_MODES: [&str; 3] = ["ask", "allowlist", "auto"];

impl Default for Delegation {
    fn default() -> Self {
        Self {
            enabled: true,
            allowed_agents: Vec::new(),
            max_permission: "accept_edits".to_string(),
            max_concurrent: 3,
            max_depth: 1,
            timeout_secs: 15 * 60,
            daily_token_budget: 2_000_000,
            weekly_usage_threshold_percent: 90.0,
            approval_timeout_secs: 120,
            approvals: "ask".to_string(),
            extra_agents: Vec::new(),
        }
    }
}

/// Hard ceiling of the context a profile may attach, in KiB. `AgentProfiles::max_context_kb` can only
/// lower it.
pub const MAX_PROFILE_CONTEXT_KB: u32 = 200;

/// `[agent_profiles]`: how the subagent profiles (`%APPDATA%\Selachi\agents\*.toml` and
/// `<project>\.selachi\agents\*.toml`) are used. `selachi-agent` reads the same section straight from
/// the file. Profiles can never raise the `[delegation]` limits; this section only restricts further.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentProfiles {
    /// Master switch: false = `--profile` / `profile` are refused and no profile is listed.
    pub enabled: bool,
    /// Also read `<project>\.selachi\agents` (they come with the repository: turn this off for projects
    /// you do not trust).
    pub project_profiles: bool,
    /// Most context (`context_files`) attached to one run, in KiB (1..=200).
    pub max_context_kb: u32,
}

impl Default for AgentProfiles {
    fn default() -> Self {
        Self {
            enabled: true,
            project_profiles: true,
            max_context_kb: MAX_PROFILE_CONTEXT_KB,
        }
    }
}

/// How a new chat starts: the agent, model, reasoning effort and permission last used (or the
/// default the user pinned in `[chat] default`).
///
/// Empty `model` / `effort` mean the agent's own default. `permission` is one of `ask`,
/// `accept_edits`, `read_only` or `full` (see `agents_driver::PermissionMode`); `agent` is the
/// picker name (`claude`, `codex`, `opencode`, ...).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatStartConfig {
    pub agent: String,
    pub model: String,
    pub effort: String,
    pub permission: String,
}

impl ChatStartConfig {
    /// `true` when every field is empty (nothing remembered yet).
    pub fn is_empty(&self) -> bool {
        self.agent.trim().is_empty()
            && self.model.trim().is_empty()
            && self.effort.trim().is_empty()
            && self.permission.trim().is_empty()
    }
}

/// `[chat]`: copying text out of the chat (PLAN section 21.1) and the configuration a new chat
/// starts with. The chat UI writes the copy toggles and the remembered start configuration back to
/// `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatConfig {
    /// Hide secrets when copying the output of a command (default on).
    pub redact_copy_commands: bool,
    /// Hide secrets when copying what the user and the assistant wrote (default off).
    pub redact_copy_text: bool,
    /// New chats start with the configuration last used (default on). Off = the defaults below.
    pub remember_last: bool,
    /// The configuration pinned by the user ("Usar como predeterminada"); it wins over
    /// `remember_last`.
    pub default: Option<ChatStartConfig>,
    /// The configuration last used in a chat. Written by the UI when a new chat starts or the
    /// user changes agent, model, effort or permission.
    pub last: Option<ChatStartConfig>,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            redact_copy_commands: true,
            redact_copy_text: false,
            remember_last: true,
            default: None,
            last: None,
        }
    }
}

/// Allowed values of `updates.channel`.
pub const UPDATE_CHANNELS: &[&str] = &["stable"];
/// Allowed values of `updates.install`.
pub const UPDATE_INSTALL_MODES: &[&str] = &["now", "on_exit"];

/// `[updates]`: how Selachi keeps itself current.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Updates {
    /// Look for a new release (30 s after start and then every 24 h). Off = never touches the network.
    pub check: bool,
    /// Release channel. Only `stable` exists (the latest non-prerelease GitHub release).
    pub channel: String,
    /// When a downloaded update is installed: `now` (when the user presses "Reiniciar y actualizar")
    /// or `on_exit` (silently when the app closes).
    pub install: String,
}

impl Default for Updates {
    fn default() -> Self {
        Self {
            check: true,
            channel: "stable".to_string(),
            install: "now".to_string(),
        }
    }
}

/// `[general]`: app-wide behaviour.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// UI language id (`"es"`). Only Spanish exists today.
    pub language: String,
    /// Ask before closing a tab or the window while a command is still running.
    pub confirm_close_running: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            language: "es".to_string(),
            confirm_close_running: true,
        }
    }
}

/// Default grammar index: the latest release of the official repository.
pub const DEFAULT_PLUGIN_INDEX_URL: &str =
    "https://github.com/YewdielMartinez/Selachi/releases/latest/download/grammars.toml";

/// `[plugins]`: where language grammars come from.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Plugins {
    /// URL of `grammars.toml` (empty = [`DEFAULT_PLUGIN_INDEX_URL`]). Must be `https://`.
    pub index_url: String,
}

impl Plugins {
    /// The index URL in effect.
    pub fn effective_index_url(&self) -> &str {
        let u = self.index_url.trim();
        if u.is_empty() {
            DEFAULT_PLUGIN_INDEX_URL
        } else {
            u
        }
    }
}

/// One panel the user can switch off. `core` panels are part of the shell and cannot be disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelSpec {
    /// Stable id, the same one the panel registers with (`"git"`, `"procs"`...).
    pub id: &'static str,
    /// Name shown in Ajustes › Complementos and in the wizard.
    pub title: &'static str,
    /// One line saying what it does.
    pub description: &'static str,
    /// Always on: terminal, files/viewer, settings and chat.
    pub core: bool,
}

/// Panels that can be switched off, in the order Ajustes shows them. Core rows come first so the
/// list explains why they cannot be toggled.
pub const PANEL_CATALOG: &[PanelSpec] = &[
    PanelSpec {
        id: "terminal",
        title: "Terminal",
        description: "La terminal y sus pestañas.",
        core: true,
    },
    PanelSpec {
        id: "files",
        title: "Archivos",
        description: "Explorador de archivos y visor.",
        core: true,
    },
    PanelSpec {
        id: "chat",
        title: "Chat",
        description: "Hilos de chat con agentes.",
        core: true,
    },
    PanelSpec {
        id: "settings",
        title: "Ajustes",
        description: "La configuración de Selachi.",
        core: true,
    },
    PanelSpec {
        id: "git",
        title: "Git",
        description: "Cambios, historial, ramas y repositorios.",
        core: false,
    },
    PanelSpec {
        id: "procs",
        title: "Procesos",
        description: "Procesos y puertos de cada pestaña.",
        core: false,
    },
    PanelSpec {
        id: "env",
        title: "Entorno",
        description: "Variables y perfiles de entorno.",
        core: false,
    },
    PanelSpec {
        id: "launcher",
        title: "Lanzadores",
        description: "Comandos guardados de un clic: npm run dev, dotnet run, túneles de AWS.",
        core: false,
    },
    PanelSpec {
        id: "notes",
        title: "Notas",
        description: "Notas Markdown por proyecto.",
        core: false,
    },
    PanelSpec {
        id: "usage",
        title: "Uso",
        description: "Consumo de los agentes de IA.",
        core: false,
    },
    PanelSpec {
        id: "attention",
        title: "Atención",
        description: "Comandos fallidos y avisos pendientes.",
        core: false,
    },
    PanelSpec {
        id: "context",
        title: "Contexto",
        description: "Contexto de la sesión activa.",
        core: false,
    },
    PanelSpec {
        id: "agentmap",
        title: "Mapa de agentes",
        description: "Subagentes y sus sesiones.",
        core: false,
    },
    PanelSpec {
        id: "doctor",
        title: "Diagnóstico",
        description: "Estado de la instalación y de los datos.",
        core: false,
    },
    PanelSpec {
        id: "mcp",
        title: "MCP",
        description: "Servidores MCP configurados y las herramientas que exponen.",
        core: false,
    },
    PanelSpec {
        id: "dronte",
        title: "Base de datos",
        description: "Árbol de conexiones, bases y tablas de Dronte, con arrastre al chat.",
        core: false,
    },
    PanelSpec {
        id: "layout",
        title: "Diseño",
        description: "Selector de diseño y presets.",
        core: false,
    },
    PanelSpec {
        id: "review",
        title: "Revisión",
        description: "Diferenciales con notas por línea.",
        core: false,
    },
];

/// Panel spec by id (trimmed, lowercase).
pub fn panel_spec(id: &str) -> Option<&'static PanelSpec> {
    let id = id.trim().to_ascii_lowercase();
    PANEL_CATALOG.iter().find(|p| p.id == id)
}

/// Whether `id` is a core panel that the user can never switch off.
pub fn panel_is_core(id: &str) -> bool {
    // `threads` is the registered id of the chat thread list (the `chat` panel is its content).
    id.trim().eq_ignore_ascii_case("threads") || panel_spec(id).is_some_and(|p| p.core)
}

/// `[panels]`: optional panels switched off by the user. A disabled panel is not registered, its
/// service is never created and its commands, rail buttons and shortcuts disappear. The core
/// panels (`terminal`, `files`, `chat`, `settings`) cannot be disabled: an id that names one is
/// ignored.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Panels {
    /// Ids of the optional panels that are off. Unknown ids are kept in the file (a newer version
    /// may know them) but have no effect.
    pub disabled: Vec<String>,
}

impl Panels {
    /// Whether `id` is enabled. Core panels are always enabled; an id of a panel this version
    /// does not know has no effect (it is left enabled).
    pub fn enabled(&self, id: &str) -> bool {
        let id = id.trim().to_ascii_lowercase();
        if panel_is_core(&id) || panel_spec(&id).is_none() {
            return true;
        }
        !self
            .disabled
            .iter()
            .any(|d| d.trim().eq_ignore_ascii_case(&id))
    }

    /// Switches `id` on or off. Core panels are ignored.
    pub fn set_enabled(&mut self, id: &str, on: bool) {
        let id = id.trim().to_ascii_lowercase();
        if panel_is_core(&id) {
            return;
        }
        self.disabled
            .retain(|d| !d.trim().eq_ignore_ascii_case(&id));
        if !on {
            self.disabled.push(id);
            self.disabled.sort();
            self.disabled.dedup();
        }
    }

    /// The off ids, trimmed, lowercase and sorted (what the file should contain).
    pub fn normalized(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .disabled
            .iter()
            .map(|d| d.trim().to_ascii_lowercase())
            .filter(|d| !d.is_empty() && !panel_is_core(d))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Canonicalises the stored list (drop core/empty ids, sort and dedupe). Returns whether it
    /// changed.
    pub fn normalize(&mut self) -> bool {
        let n = self.normalized();
        if self.disabled == n {
            false
        } else {
            self.disabled = n;
            true
        }
    }

    /// All optional panel ids that are off.
    pub fn disabled_optional(&self) -> Vec<&str> {
        PANEL_CATALOG
            .iter()
            .filter(|p| !p.core && !self.enabled(p.id))
            .map(|p| p.id)
            .collect()
    }

    /// A config with every optional panel on (the stock default).
    pub fn all_enabled() -> Self {
        Self::default()
    }

    /// Every optional panel off ("Mínimo": only terminal, files, chat and settings remain).
    pub fn minimal() -> Self {
        let mut p = Self::default();
        for spec in PANEL_CATALOG.iter().filter(|p| !p.core) {
            p.set_enabled(spec.id, false);
        }
        p
    }

    /// The "Desarrollo" preset: git, processes, environment and notes are on; the rest is off.
    pub fn development() -> Self {
        const ON: [&str; 4] = ["git", "procs", "env", "notes"];
        let mut p = Self::default();
        for spec in PANEL_CATALOG.iter().filter(|p| !p.core) {
            p.set_enabled(spec.id, ON.contains(&spec.id));
        }
        p
    }
}

/// Name of the panel presets of the wizard and Ajustes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelPreset {
    Minimal,
    Development,
    All,
}

impl PanelPreset {
    pub const ALL: [PanelPreset; 3] = [
        PanelPreset::Minimal,
        PanelPreset::Development,
        PanelPreset::All,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            PanelPreset::Minimal => "Mínimo",
            PanelPreset::Development => "Desarrollo",
            PanelPreset::All => "Todo",
        }
    }

    pub fn panels(self) -> Panels {
        match self {
            PanelPreset::Minimal => Panels::minimal(),
            PanelPreset::Development => Panels::development(),
            PanelPreset::All => Panels::all_enabled(),
        }
    }

    /// The preset whose selection matches `panels`, if any. The stored list is normalised first
    /// (order and unknown ids do not affect the match).
    pub fn detect(panels: &Panels) -> Option<PanelPreset> {
        let mut given = panels.clone();
        given.normalize();
        Self::ALL.into_iter().find(|p| p.panels() == given)
    }
}

/// Where git worktrees created by Selachi live (`[git] worktrees`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WorktreeLocation {
    /// Next to the repository folder (`<repo>-<branch>`).
    #[default]
    Beside,
    /// In `<repo>\.worktrees`.
    Inside,
    /// One folder for all of them.
    Custom(String),
}

impl WorktreeLocation {
    /// `"beside"`, `"inside"` or the folder path.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Beside => "beside",
            Self::Inside => "inside",
            Self::Custom(p) => p,
        }
    }

    /// Parses the config string; empty means the default.
    pub fn parse(s: &str) -> Self {
        let s = s.trim();
        match s.to_ascii_lowercase().as_str() {
            "" | "beside" => Self::Beside,
            "inside" => Self::Inside,
            _ => Self::Custom(s.to_string()),
        }
    }
}

impl Serialize for WorktreeLocation {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for WorktreeLocation {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self::parse(&String::deserialize(d)?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    Oled,
    System,
}

/// Visual style of the UI icon set (`mk_icons::IconSet`): 16 px pixel-art or 24 px line icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IconStyle {
    #[default]
    Pixel,
    Stroke,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub mode: ThemeMode,
    /// Brand accent as `#RRGGBB`.
    pub accent: String,
    pub ui_font: String,
    pub mono_font: String,
    /// Terminal font size in points.
    pub mono_size: f64,
    /// Line height multiplier for the terminal grid.
    pub line_height: f64,
    pub translucency: Translucency,
    /// Style of the UI icons: `"pixel"` (default) or `"stroke"`.
    pub icon_style: IconStyle,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            mode: ThemeMode::Dark,
            accent: "#00AAFF".to_string(),
            ui_font: "DM Sans".to_string(),
            mono_font: "Geist Mono".to_string(),
            mono_size: 13.0,
            line_height: 1.3,
            translucency: Translucency::default(),
            icon_style: IconStyle::default(),
        }
    }
}

impl Appearance {
    /// Accent as an `(r, g, b)` triple, or `None` if the string is not a valid hex colour.
    pub fn accent_rgb(&self) -> Option<(u8, u8, u8)> {
        parse_hex_color(&self.accent)
    }
}

/// Parse `#RGB` or `#RRGGBB` (the `#` is optional).
pub fn parse_hex_color(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.trim().trim_start_matches('#');
    if !h.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        6 => Some((byte(0)?, byte(2)?, byte(4)?)),
        3 => {
            let nib = |i: usize| {
                u8::from_str_radix(h.get(i..i + 1)?, 16)
                    .ok()
                    .map(|v| v * 17)
            };
            Some((nib(0)?, nib(1)?, nib(2)?))
        }
        _ => None,
    }
}

/// Window translucency. Opacities are `0.0..=1.0` (1.0 = fully opaque).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Translucency {
    pub sidebar: f64,
    pub main: f64,
    /// Blur the backdrop behind translucent areas (Windows acrylic/mica).
    pub blur: bool,
}

impl Default for Translucency {
    fn default() -> Self {
        Self {
            sidebar: 1.0,
            main: 1.0,
            blur: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CursorStyle {
    #[default]
    Block,
    Bar,
    Underline,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Terminal {
    /// Name of the profile to open by default. Empty = auto-detect.
    pub default_profile: String,
    /// Scrollback lines kept in memory (never persisted).
    pub scrollback: u32,
    pub cursor_style: CursorStyle,
    pub copy_on_select: bool,
    /// Ctrl+V pastes (instead of sending ^V to the program).
    pub paste_ctrl_v: bool,
    /// Smart tint: errors, warnings, successes, paths and URLs of the output get a subtle theme
    /// colour, only on text the program left uncoloured (applied live).
    pub smart_tint: bool,
    /// Tab completion and inline predictions of the shell (PSReadLine).
    pub completion: Completion,
}

impl Default for Terminal {
    fn default() -> Self {
        Self {
            default_profile: String::new(),
            scrollback: 10_000,
            cursor_style: CursorStyle::Block,
            copy_on_select: false,
            paste_ctrl_v: true,
            smart_tint: true,
            completion: Completion::default(),
        }
    }
}

/// What the Tab key does in the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabMode {
    /// Accept the inline suggestion if there is one, otherwise open the completion menu.
    #[default]
    Smart,
    /// `TabCompleteNext`: cycle through the completions.
    Complete,
    /// `MenuComplete`: always open the completion menu.
    Menu,
    /// Leave the shell's own binding alone.
    Native,
}

impl TabMode {
    fn env_value(self) -> &'static str {
        match self {
            Self::Smart => "smart",
            Self::Complete => "complete",
            Self::Menu => "menu",
            Self::Native => "native",
        }
    }
}

/// Where inline predictions come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PredictionSource {
    /// Command history only.
    #[default]
    History,
    /// History plus prediction plugins (PSReadLine 2.2+; falls back to history).
    HistoryAndPlugin,
    /// No predictions.
    Off,
    /// Leave the shell's own setting alone.
    Native,
}

impl PredictionSource {
    fn env_value(self) -> &'static str {
        match self {
            Self::History => "history",
            Self::HistoryAndPlugin => "history_and_plugin",
            Self::Off => "off",
            Self::Native => "native",
        }
    }
}

/// How predictions are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PredictionView {
    /// Gray text after the cursor.
    #[default]
    Inline,
    /// A list under the prompt.
    List,
    /// Leave the shell's own setting alone.
    Native,
}

impl PredictionView {
    fn env_value(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::List => "list",
            Self::Native => "native",
        }
    }
}

/// `[terminal.completion]`: applied by the shell integration through environment variables
/// (see [`Config::completion_env`]); never touches the user's profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Completion {
    pub tab: TabMode,
    pub prediction: PredictionSource,
    pub prediction_view: PredictionView,
    /// Key that accepts the next word of the suggestion (`"Ctrl+RightArrow"`).
    /// `"native"` leaves the key alone; empty = the default.
    pub accept_word_key: String,
}

impl Default for Completion {
    fn default() -> Self {
        Self {
            tab: TabMode::Smart,
            prediction: PredictionSource::History,
            prediction_view: PredictionView::Inline,
            accept_word_key: "Ctrl+RightArrow".to_string(),
        }
    }
}

impl Completion {
    /// The environment variables `integration.ps1` reads. All four are always present, so the
    /// settings count as explicit (they override a custom binding from the user's profile
    /// except in `native` mode).
    pub fn env(&self) -> Vec<(String, String)> {
        let key = self.accept_word_key.trim();
        vec![
            (
                "SELACHI_TAB_MODE".to_string(),
                self.tab.env_value().to_string(),
            ),
            (
                "SELACHI_PREDICTION".to_string(),
                self.prediction.env_value().to_string(),
            ),
            (
                "SELACHI_PREDICTION_VIEW".to_string(),
                self.prediction_view.env_value().to_string(),
            ),
            (
                "SELACHI_ACCEPT_WORD_KEY".to_string(),
                if key.is_empty() {
                    "Ctrl+RightArrow"
                } else {
                    key
                }
                .to_string(),
            ),
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WeekStart {
    #[default]
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDefault {
    #[default]
    Ask,
    AcceptEdits,
    ReadOnly,
    Full,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Agents {
    pub usage_week_start: WeekStart,
    pub show_estimates: bool,
    pub permission_default: PermissionDefault,
    /// Install the Claude Code statusline hook (reads exact context/cost numbers).
    pub claude_statusline_hook: bool,
    /// Experimental: ask Anthropic's OAuth usage endpoint for the exact 5 h / weekly limits.
    pub oauth_usage_endpoint: bool,
    /// `[agents.live_limits]`: which providers the usage panel asks for their live limits, and only
    /// while it is open.
    pub live_limits: LiveLimits,
    /// `[agents.auto_compact.<agent>]`: automatic compaction per agent (`claude`, `codex`...).
    /// An agent without a row uses the defaults (on, at 75 %).
    pub auto_compact: BTreeMap<String, AutoCompact>,
    /// `[agents.models.<agent>]`: the model picker's pins, default and recents per agent.
    pub models: BTreeMap<String, AgentModelPrefs>,
    /// `[[agents.claude_accounts]]`: extra Claude Code logins, each with its own `CLAUDE_CONFIG_DIR`.
    /// The default account (no override, `~/.claude`) is implicit and is not listed.
    pub claude_accounts: Vec<ClaudeAccount>,
    /// Id of the account new Claude chats use; empty (or unknown) = the default `~/.claude`.
    pub active_claude_account: String,
    /// Size cap in KB of the project memory (`type: memory` notes) sent when a chat session
    /// starts; 0 turns it off.
    pub memory_kb: u32,
}

impl Agents {
    /// The account new Claude chats use, `None` for the default one.
    pub fn active_account(&self) -> Option<&ClaudeAccount> {
        self.claude_accounts
            .iter()
            .find(|a| a.id == self.active_claude_account)
    }

    /// The account after the active one (the default account sits between the last and the
    /// first): the id to store in `active_claude_account`, empty for the default.
    pub fn next_account_id(&self) -> String {
        let ids = self.claude_accounts.iter().map(|a| a.id.as_str());
        let cur = self.active_account().map(|a| a.id.as_str());
        match cur {
            None => ids.clone().next().unwrap_or_default().to_string(),
            Some(c) => ids
                .skip_while(|id| *id != c)
                .nth(1)
                .unwrap_or_default()
                .to_string(),
        }
    }
}

impl Default for Agents {
    fn default() -> Self {
        Self {
            usage_week_start: WeekStart::Monday,
            show_estimates: true,
            permission_default: PermissionDefault::Ask,
            claude_statusline_hook: false,
            oauth_usage_endpoint: false,
            live_limits: LiveLimits::default(),
            auto_compact: BTreeMap::new(),
            models: BTreeMap::new(),
            claude_accounts: Vec::new(),
            active_claude_account: String::new(),
            memory_kb: 8,
        }
    }
}

/// A Claude Code login kept apart from the others: Claude reads its credentials, settings and
/// sessions from `CLAUDE_CONFIG_DIR`, so one folder per account is all the isolation needed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClaudeAccount {
    /// Stable key (`trabajo`); never changes when the account is renamed.
    pub id: String,
    pub name: String,
    pub config_dir: String,
    /// Copy `CLAUDE.md`, `settings.json`, `skills/`, `agents/` and `commands/` from the default
    /// account when logging in or switching to this one (never the credentials).
    pub share_settings: bool,
}

impl ClaudeAccount {
    /// A new account called `name`: the id is its slug (made unique among `existing`) and the
    /// folder is `<home>\.claude-<id>`.
    pub fn new(name: &str, home: &std::path::Path, existing: &[ClaudeAccount]) -> Self {
        let slug = name
            .trim()
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        let base = if slug.is_empty() {
            "cuenta".to_string()
        } else {
            slug
        };
        let mut id = base.clone();
        let mut n = 2;
        while existing.iter().any(|a| a.id == id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        Self {
            config_dir: home
                .join(format!(".claude-{id}"))
                .to_string_lossy()
                .into_owned(),
            id,
            name: name.trim().to_string(),
            share_settings: false,
        }
    }
}

/// `[agents.live_limits]`: one switch per provider whose usage endpoint the usage panel queries.
/// Opencode Go has a documented endpoint; Claude and Codex use undocumented ones (they may change).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveLimits {
    pub opencode: bool,
    pub claude: bool,
    pub codex: bool,
}

impl Default for LiveLimits {
    fn default() -> Self {
        Self {
            opencode: true,
            claude: true,
            codex: true,
        }
    }
}

/// Most pinned models kept per agent.
pub const MAX_PINNED_MODELS: usize = 50;
/// Most recent models kept per agent (the picker shows three).
pub const MAX_RECENT_MODELS: usize = 3;

/// `[agents.models.<agent>]`: what the model picker of one agent remembers. Ids are the ones the
/// agent lists (`opencode/big-pickle`); a model that is no longer listed is simply not shown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentModelPrefs {
    /// The model new chats of this agent start with; empty = the agent's own default. (A string, not
    /// an `Option`: the config writer keeps a key that is absent from the new value, so an unset
    /// default must be written as an empty string to be removed.)
    pub default: String,
    /// Starred models, shown first in the picker, in the order they were starred.
    pub pinned: Vec<String>,
    /// The models used last, most recent first.
    pub recent: Vec<String>,
}

impl AgentModelPrefs {
    /// The default model, `None` when the agent's own default is used.
    pub fn default_model(&self) -> Option<&str> {
        Some(self.default.trim()).filter(|d| !d.is_empty())
    }

    /// Stars `id`, or un-stars it when it is already starred.
    pub fn toggle_pin(&mut self, id: &str) {
        if let Some(i) = self.pinned.iter().position(|p| p == id) {
            self.pinned.remove(i);
        } else {
            self.pinned.push(id.to_string());
            self.pinned.truncate(MAX_PINNED_MODELS);
        }
    }

    /// `id` becomes the most recent model (the list keeps [`MAX_RECENT_MODELS`]).
    pub fn note_used(&mut self, id: &str) {
        self.recent.retain(|r| r != id);
        self.recent.insert(0, id.to_string());
        self.recent.truncate(MAX_RECENT_MODELS);
    }
}

/// `[agents.auto_compact.<agent>]`: when a thread's context passes `at_percent` of its window at
/// the end of a turn, Selachi asks the agent to compact it (Claude Code `/compact`). The
/// threshold is kept between 50 and 95.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoCompact {
    pub enabled: bool,
    pub at_percent: u8,
}

impl Default for AutoCompact {
    fn default() -> Self {
        Self {
            enabled: true,
            at_percent: 75,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitConfig {
    /// Ask before commit, push, pull, publish and switch. `false` skips only those; destructive or
    /// irreversible operations (force-push, hard reset, discard, branch delete, worktree removal,
    /// checkpoint restore) always ask.
    pub confirm_sensitive: bool,
    /// Command that opens a file in the user's editor (empty = the system default).
    pub external_editor: String,
    /// Where new worktrees are created.
    pub worktrees: WorktreeLocation,
    /// Show the PR and CI state of the current branch through the system `gh` (hidden when `gh` is
    /// missing or not logged in). Queries happen on branch change, after a push, on demand and on
    /// window focus (at most every 5 minutes): never in the background.
    pub pr_status: bool,
    /// Extra folders scanned (two levels deep) for repositories in the "Repositorios" view. The
    /// open projects are always included. Empty = only the open projects.
    pub repo_roots: Vec<std::path::PathBuf>,
    /// Days without a commit after which a repository counts as inactive in the "Repositorios" view.
    pub repo_stale_days: u32,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            confirm_sensitive: true,
            external_editor: String::new(),
            worktrees: WorktreeLocation::Beside,
            pr_status: true,
            repo_roots: Vec::new(),
            repo_stale_days: 30,
        }
    }
}

/// `[session]`: qué se restaura al abrir la aplicación.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionConfig {
    /// Reabre las pestañas, los paneles divididos y sus carpetas de la última vez.
    /// Nunca se guarda el contenido de la terminal (ni el scrollback ni el entorno).
    pub restore: bool,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self { restore: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoStop {
    #[default]
    Ask,
    Always,
    Never,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Processes {
    /// What to do with processes a thread started when the thread is closed.
    pub auto_stop_on_thread_close: AutoStop,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionConfig {
    /// Command history older than this is pruned (0 = keep forever).
    pub history_days: u32,
    /// Raw agent usage events older than this are pruned (applied by `agents_svc`).
    pub usage_raw_days: u32,
    /// Hard cap on command-history rows (0 = no cap).
    pub history_max_rows: u32,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            history_days: 90,
            usage_raw_days: 30,
            history_max_rows: 500_000,
        }
    }
}

impl Config {
    /// Whether the panel `id` is enabled (`[panels] disabled`). Core panels are always enabled.
    pub fn panel_enabled(&self, id: &str) -> bool {
        self.panels.enabled(id)
    }

    /// Environment variables for the shell integration (Tab mode, predictions, accept-word key).
    ///
    /// Pass them to `term_core::Session::spawn_with_env`.
    pub fn completion_env(&self) -> Vec<(String, String)> {
        self.terminal.completion.env()
    }

    /// Semantic problems that serde cannot catch. A non-empty result makes the
    /// config invalid (the previous good one is kept on hot reload).
    pub fn validate(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let a = &self.appearance;
        if a.accent_rgb().is_none() {
            problems.push(format!(
                "appearance.accent = {:?} is not a hex colour (#RRGGBB)",
                a.accent
            ));
        }
        if !(a.mono_size.is_finite() && (4.0..=96.0).contains(&a.mono_size)) {
            problems.push(format!(
                "appearance.mono_size = {} must be within 4..=96",
                a.mono_size
            ));
        }
        if !(a.line_height.is_finite() && (0.8..=3.0).contains(&a.line_height)) {
            problems.push(format!(
                "appearance.line_height = {} must be within 0.8..=3.0",
                a.line_height
            ));
        }
        for (name, v) in [
            ("appearance.translucency.sidebar", a.translucency.sidebar),
            ("appearance.translucency.main", a.translucency.main),
        ] {
            if !(v.is_finite() && (0.0..=1.0).contains(&v)) {
                problems.push(format!("{name} = {v} must be within 0.0..=1.0"));
            }
        }
        if self.terminal.scrollback > 1_000_000 {
            problems.push(format!(
                "terminal.scrollback = {} exceeds the 1000000 line limit",
                self.terminal.scrollback
            ));
        }
        let key = &self.terminal.completion.accept_word_key;
        if key.len() > 64 || key.chars().any(|c| c.is_control() || c == '\'' || c == '"') {
            problems.push(format!(
                "terminal.completion.accept_word_key = {key:?} is not a key chord (e.g. \"Ctrl+RightArrow\")"
            ));
        }
        let url = self.plugins.index_url.trim();
        if !url.is_empty() && !url.starts_with("https://") {
            problems.push(format!(
                "plugins.index_url = {url:?} must start with https://"
            ));
        }
        if self.git.external_editor.chars().any(char::is_control) {
            problems.push("git.external_editor must not contain line breaks".to_string());
        }
        let d = &self.delegation;
        if !matches!(
            d.max_permission
                .trim()
                .to_ascii_lowercase()
                .replace('-', "_")
                .as_str(),
            "read_only" | "readonly" | "ask" | "accept_edits"
        ) {
            problems.push(format!(
                "delegation.max_permission = {:?} must be read_only, ask or accept_edits",
                d.max_permission
            ));
        }
        if !(1..=16).contains(&d.max_concurrent) {
            problems.push(format!(
                "delegation.max_concurrent = {} must be within 1..=16",
                d.max_concurrent
            ));
        }
        if !(1..=4).contains(&d.max_depth) {
            problems.push(format!(
                "delegation.max_depth = {} must be within 1..=4",
                d.max_depth
            ));
        }
        if !(10..=86_400).contains(&d.timeout_secs) {
            problems.push(format!(
                "delegation.timeout_secs = {} must be within 10..=86400",
                d.timeout_secs
            ));
        }
        if !(5..=3_600).contains(&d.approval_timeout_secs) {
            problems.push(format!(
                "delegation.approval_timeout_secs = {} must be within 5..=3600",
                d.approval_timeout_secs
            ));
        }
        if !(d.weekly_usage_threshold_percent.is_finite()
            && (0.0..=100.0).contains(&d.weekly_usage_threshold_percent))
        {
            problems.push(format!(
                "delegation.weekly_usage_threshold_percent = {} must be within 0..=100",
                d.weekly_usage_threshold_percent
            ));
        }
        if !APPROVAL_MODES.contains(&d.approvals.as_str()) {
            problems.push(format!(
                "delegation.approvals = {:?} must be \"ask\", \"allowlist\" or \"auto\"",
                d.approvals
            ));
        }
        if d.extra_agents.len() > MAX_EXTRA_AGENTS {
            problems.push(format!(
                "delegation.extra_agents has {} entries; at most {MAX_EXTRA_AGENTS}",
                d.extra_agents.len()
            ));
        }
        if d.extra_agents.iter().any(|a| {
            a.trim().is_empty()
                || a.chars().count() > MAX_EXTRA_AGENT_CHARS
                || a.chars().any(char::is_control)
        }) {
            problems.push(
                "delegation.extra_agents entries must be non-empty single-line names".to_string(),
            );
        }
        if !(1..=MAX_PROFILE_CONTEXT_KB).contains(&self.agent_profiles.max_context_kb) {
            problems.push(format!(
                "agent_profiles.max_context_kb = {} must be within 1..={MAX_PROFILE_CONTEXT_KB}",
                self.agent_profiles.max_context_kb
            ));
        }
        if !UPDATE_CHANNELS.contains(&self.updates.channel.as_str()) {
            problems.push(format!(
                "updates.channel = {:?} must be \"stable\"",
                self.updates.channel
            ));
        }
        if !UPDATE_INSTALL_MODES.contains(&self.updates.install.as_str()) {
            problems.push(format!(
                "updates.install = {:?} must be \"now\" or \"on_exit\"",
                self.updates.install
            ));
        }
        for (i, p) in self.profiles.iter().enumerate() {
            if p.name.trim().is_empty() || p.program.trim().is_empty() {
                problems.push(format!("profiles[{i}] needs a non-empty name and program"));
            }
        }
        problems
    }
}

#[cfg(test)]
mod chat_config_tests {
    use super::*;

    #[test]
    fn chat_starts_remembering_and_a_pinned_default_wins() {
        let d = ChatConfig::default();
        assert!(d.remember_last);
        assert!(d.default.is_none() && d.last.is_none());

        let toml = r#"
remember_last = false
default = { agent = "codex", model = "gpt-5-codex", effort = "high", permission = "accept_edits" }
last = { agent = "opencode", model = "", effort = "", permission = "ask" }
"#;
        let c: ChatConfig = toml::from_str(toml).unwrap();
        assert!(!c.remember_last);
        let d = c.default.unwrap();
        assert_eq!(
            (d.agent.as_str(), d.model.as_str(), d.permission.as_str()),
            ("codex", "gpt-5-codex", "accept_edits")
        );
        assert_eq!(c.last.unwrap().agent, "opencode");
    }

    #[test]
    fn an_empty_start_config_is_ignored() {
        assert!(ChatStartConfig::default().is_empty());
        let t: ChatConfig = toml::from_str(
            "default = { agent = \"\", model = \"\", effort = \"\", permission = \"\" }",
        )
        .unwrap();
        assert!(t.default.unwrap().is_empty());
    }
}
