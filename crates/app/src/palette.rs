//! Wiring of the command palette (`Ctrl+K`, PLAN A1): the host actions it lists, the quoting of
//! shell lines, and the translation of git actions into lines typed at the prompt.
//!
//! The palette executes nothing: it emits a `PaletteEvent` and the shell handles it
//! (`AppShell::on_palette`).

use std::path::Path;
use std::sync::Mutex;

use ui_kit::Icon;
use ui_palette::ActionEntry;

/// Ids of the host actions (what `PaletteEvent::Action` carries).
pub mod id {
    pub const TAB_NEW: &str = "tab.new";
    pub const TAB_NEW_TERMINAL: &str = "tab.new_terminal";
    pub const CHAT_NEW: &str = "chat.new";
    pub const TAB_CLOSE: &str = "tab.close";
    /// «Renombrar pestaña»: the in-place title editor of the active tab (also F2, menu R).
    pub const TAB_RENAME: &str = "tab.rename";
    pub const TAB_NEXT: &str = "tab.next";
    pub const TAB_PREV: &str = "tab.prev";
    pub const TAB_ORDER_NEXT: &str = "tab.order_next";
    pub const TAB_ORDER_PREV: &str = "tab.order_prev";
    pub const TAB_PIN: &str = "tab.pin";
    pub const TAB_CLOSE_OTHERS: &str = "tab.close_others";
    pub const TAB_CLOSE_RIGHT: &str = "tab.close_right";
    pub const TAB_CLOSE_PROJECT: &str = "tab.close_project";
    pub const TAB_LIST: &str = "tab.list";
    pub const CHAT_DOCK_RIGHT: &str = "chat.dock_right";
    pub const CHAT_DOCK_BOTTOM: &str = "chat.dock_bottom";
    pub const CHAT_UNDOCK: &str = "chat.undock";
    pub const LAYOUT_TOGGLE: &str = "layout.toggle";
    pub const THEME_TOGGLE: &str = "theme.toggle";
    pub const FULLSCREEN: &str = "window.fullscreen";
    pub const REVIEW_OPEN: &str = "review.open";
    pub const ATTENTION_NEXT: &str = "attention.next";
    /// «Ir a Dronte»: trae Dronte al frente (`focus` por la tubería, sin contexto).
    pub const DRONTE_FOCUS: &str = "dronte.focus";
    pub const SETTINGS_OPEN: &str = "settings.open";
    pub const SIDEBAR_TOGGLE: &str = "sidebar.toggle";
    pub const AGENTMAP_OPEN: &str = "agentmap.open";
    /// «Limpiar terminados»: hide every finished subagent of the map right away.
    pub const AGENTMAP_CLEANUP: &str = "agentmap.cleanup";
    /// «Enviar al equipo…»: the chat composer's text goes to a team (ola 11).
    pub const TEAM_SEND: &str = "team.send";
    pub const PROJECT_ADD: &str = "project.add";
    /// «Cambiar cuenta de Claude»: the next account becomes the one new chats use.
    pub const CLAUDE_ACCOUNT_NEXT: &str = "claude.account_next";
    /// «Programar mensaje en esta terminal…».
    pub const SCHEDULE_TERMINAL: &str = "schedule.terminal";
    /// «Mensajes programados».
    pub const SCHEDULE_LIST: &str = "schedule.list";
    /// «Historial de comandos…»: the searchable shell history overlay.
    pub const HISTORY_OPEN: &str = "history.open";
    /// «Mis comandos recientes de este proyecto»: the same overlay, opened on the project.
    pub const TERMINAL_RECENT: &str = "terminal.recent_commands";
    /// «Git: ver historial»: the git panel opens its history browser.
    pub const GIT_HISTORY: &str = "git.history";
    /// «Git: repositorios»: the git panel opens its list of repositories.
    pub const GIT_REPOS: &str = "git.repos";
    /// «Liberar puerto…»: the procs panel opens on its Puertos list (free one from there).
    pub const PORT_FREE: &str = "port.free";
    /// «Entorno: revisar .env»: opens the environment panel (envkit).
    pub const ENV_REVIEW: &str = "env.review";
    /// «API: ejecutar petición»: runs the request under the active viewer's line.
    pub const HTTP_RUN: &str = "http.run";
    /// «Buscar en el proyecto»: opens the search panel (Ctrl+Shift+F).
    pub const SEARCH_PROJECT: &str = "search.project";
    /// «Abrir lanzador»: shows the launcher panel (`ui_launcher`).
    pub const LAUNCHER_OPEN: &str = "launcher.open";
    /// «Ejecutar lanzador…»: the palette narrows to the launchers of the project and the global
    /// ones; picking one runs it.
    pub const LAUNCHER_PICK: &str = "launcher.pick";
    /// Prefix of the entries `launcher_entries` builds (`launcher.run:<id>`).
    pub const LAUNCHER_RUN_PREFIX: &str = "launcher.run:";
    pub const PANEL_PREFIX: &str = "panel.";
    /// «Archivo activo: …»: the file of the active viewer tab, opened through the shell.
    pub const FILE_PREFIX: &str = "file.";
    /// Quick open (`Ctrl+P`): the picked project file. The payload is
    /// `"<v|e>\t<line, 0 = none>\t<absolute path>"` (see `app_shell::quick_open`).
    pub const QUICK_OPEN_PREFIX: &str = "quickopen:";
}

/// The «Lanzador: …» entries the palette lists now (filled when the user asks to run one).
static LAUNCHER_ENTRIES: Mutex<Vec<ActionEntry>> = Mutex::new(Vec::new());

/// Replaces the launcher entries the palette lists.
pub fn set_launcher_entries(entries: Vec<ActionEntry>) {
    if let Ok(mut g) = LAUNCHER_ENTRIES.lock() {
        *g = entries;
    }
}

/// One «Lanzador: <name>» entry per launcher that applies to `root`: the project's first, then
/// the global ones. Launchers of other projects are left out.
pub fn launcher_entries(items: &[ui_launcher::Launcher], root: Option<&Path>) -> Vec<ActionEntry> {
    let project = items
        .iter()
        .filter(|l| root.is_some_and(|r| l.belongs_to(r)));
    let global = items.iter().filter(|l| l.project.is_none());
    project
        .chain(global)
        .map(|l| {
            ActionEntry::new(
                format!("{}{}", id::LAUNCHER_RUN_PREFIX, l.id),
                format!("Lanzador: {}", l.name),
            )
            .icon(Icon::Play)
            .keywords(format!("lanzador ejecutar {}", l.command))
        })
        .collect()
}

/// The actions of the palette's `>` scope. Panels are added by the shell from the registry.
pub fn base_actions() -> Vec<ActionEntry> {
    vec![
        ActionEntry::new(id::TAB_NEW, "Nueva pestaña")
            .icon(Icon::Plus)
            .keywords("terminal chat crear abrir"),
        ActionEntry::new(id::TAB_NEW_TERMINAL, "Nueva terminal")
            .icon(Icon::Terminal)
            .keywords("pestaña shell crear abrir"),
        ActionEntry::new(id::CHAT_NEW, "Nuevo chat con un agente")
            .icon(Icon::Agents)
            .keywords("hilo conversación claude codex opencode agente"),
        ActionEntry::new(id::CLAUDE_ACCOUNT_NEXT, "Cambiar cuenta de Claude")
            .icon(Icon::Agents)
            .keywords("claude cuenta account trabajo personal login cambiar alternar"),
        ActionEntry::new(id::PROJECT_ADD, "Agregar proyecto…")
            .icon(Icon::Folder)
            .keywords("carpeta proyecto abrir crear nuevo espacio"),
        ActionEntry::new(id::CHAT_DOCK_RIGHT, "Chat como panel a la derecha")
            .icon(Icon::SidebarLeft)
            .keywords("acoplar dock hilo conversación lateral"),
        ActionEntry::new(id::CHAT_DOCK_BOTTOM, "Chat como panel abajo")
            .icon(Icon::Layout)
            .keywords("acoplar dock hilo conversación inferior"),
        ActionEntry::new(id::CHAT_UNDOCK, "Volver el chat a pestañas")
            .icon(Icon::Expand)
            .keywords("acoplar dock panel desacoplar"),
        ActionEntry::new(id::TAB_CLOSE, "Cerrar pestaña")
            .icon(Icon::Close)
            .keywords("terminal"),
        ActionEntry::new(id::TAB_RENAME, "Renombrar pestaña")
            .icon(Icon::Edit)
            .keywords("título nombre terminal chat hilo proyecto f2"),
        ActionEntry::new(id::TAB_NEXT, "Pestaña usada antes")
            .icon(Icon::ChevronRight)
            .keywords("reciente mru alternar anterior"),
        ActionEntry::new(id::TAB_PREV, "Pestaña usada antes (al revés)").icon(Icon::ChevronRight),
        ActionEntry::new(id::TAB_ORDER_NEXT, "Pestaña vecina a la derecha")
            .icon(Icon::ChevronRight),
        ActionEntry::new(id::TAB_ORDER_PREV, "Pestaña vecina a la izquierda")
            .icon(Icon::ChevronRight),
        ActionEntry::new(id::TAB_LIST, "Buscar entre las pestañas abiertas")
            .icon(Icon::Search)
            .keywords("lista todas pestañas archivos proyectos desbordamiento"),
        ActionEntry::new(id::TAB_PIN, "Fijar o desfijar la pestaña")
            .icon(Icon::Pin)
            .keywords("anclar mantener"),
        ActionEntry::new(
            id::TAB_CLOSE_OTHERS,
            "Cerrar las demás pestañas del proyecto",
        )
        .icon(Icon::Close),
        ActionEntry::new(id::TAB_CLOSE_RIGHT, "Cerrar las pestañas de la derecha")
            .icon(Icon::Close),
        ActionEntry::new(
            id::TAB_CLOSE_PROJECT,
            "Cerrar todas las pestañas del proyecto",
        )
        .icon(Icon::Close),
        ActionEntry::new(id::LAYOUT_TOGGLE, "Panel de layout")
            .icon(Icon::Layout)
            .keywords("diseño preset"),
        ActionEntry::new(id::THEME_TOGGLE, "Cambiar tema")
            .icon(Icon::Settings)
            .keywords("claro oscuro oled"),
        ActionEntry::new(id::REVIEW_OPEN, "Revisar cambios")
            .icon(Icon::Review)
            .keywords("diff notas agente review"),
        ActionEntry::new(ui_notes::ACTION_QUICK, "Nota rápida…")
            .icon(Icon::Note)
            .keywords("nota notas apuntar capturar"),
        ActionEntry::new(id::HISTORY_OPEN, "Historial de comandos…")
            .icon(Icon::History)
            .keywords("comando comandos historial buscar shell ejecutar insertar fallidos"),
        ActionEntry::new(
            id::TERMINAL_RECENT,
            "Mis comandos recientes de este proyecto",
        )
        .icon(Icon::History)
        .keywords("mis comandos recientes proyecto historial terminal tecleados mios"),
        ActionEntry::new(id::GIT_HISTORY, "Git: ver historial")
            .icon(Icon::History)
            .keywords("git historial commits log archivos diff cambios autor fecha"),
        ActionEntry::new(id::GIT_REPOS, "Git: repositorios")
            .icon(Icon::Folder)
            .keywords(
                "git repositorios repos proyectos carpetas ramas cambios fetch adelantado atrasado",
            ),
        ActionEntry::new(id::PORT_FREE, "Liberar puerto…")
            .icon(Icon::Stop)
            .keywords("puerto puertos liberar matar proceso port kill cerrar escucha dev servidor"),
        ActionEntry::new(id::ENV_REVIEW, "Entorno: revisar .env")
            .icon(Icon::Lock)
            .keywords("env dotenv variables secretos gitignore claves terminal"),
        ActionEntry::new(id::LAUNCHER_OPEN, "Abrir lanzador")
            .icon(Icon::Bolt)
            .keywords("lanzador lanzadores comandos guardados npm dotnet docker tunel panel abrir"),
        ActionEntry::new(id::LAUNCHER_PICK, "Ejecutar lanzador…")
            .icon(Icon::Play)
            .keywords(
                "lanzador lanzadores ejecutar correr iniciar npm dotnet docker tunel aws dev",
            ),
        ActionEntry::new(
            id::HTTP_RUN,
            "API: ejecutar petición bajo el cursor / del archivo activo",
        )
        .icon(Icon::Play)
        .keywords("http rest api petición request ejecutar endpoint curl"),
        ActionEntry::new(id::ATTENTION_NEXT, "Siguiente en atención")
            .icon(Icon::Attention)
            .keywords("cola espera aprobación"),
        ActionEntry::new(id::SEARCH_PROJECT, "Buscar en el proyecto")
            .icon(Icon::Search)
            .keywords("buscar búsqueda texto grep encontrar proyecto archivos coincidencias"),
        ActionEntry::new(id::SETTINGS_OPEN, "Ajustes")
            .icon(Icon::Settings)
            .keywords("configuración opciones preferencias"),
        ActionEntry::new(id::DRONTE_FOCUS, "Ir a Dronte")
            .icon(Icon::Grid)
            .keywords("dronte base de datos sql conexión traer foco"),
        ActionEntry::new(id::AGENTMAP_OPEN, "Mapa de subagentes")
            .icon(ui_agentmap::MAP_ICON)
            .keywords("delegaciones árbol grafo agentes harness orquestador"),
        ActionEntry::new(
            id::AGENTMAP_CLEANUP,
            "Limpiar terminados del mapa de subagentes",
        )
        .icon(Icon::Trash)
        .keywords("quitar esconder terminados subagentes limpiar"),
        ActionEntry::new(id::TEAM_SEND, "Enviar al equipo…")
            .icon(Icon::Delegate)
            .keywords(
                "equipo roles tester seguridad backend frontend tarea composer enviar agentes",
            ),
        ActionEntry::new(id::SCHEDULE_TERMINAL, "Programar mensaje en esta terminal…")
            .icon(Icon::History)
            .keywords("programado enviar hora fecha terminal temporizador"),
        ActionEntry::new(id::SCHEDULE_LIST, "Mensajes programados")
            .icon(Icon::History)
            .keywords("programados enviar hora fecha lista cancelar"),
        ActionEntry::new(id::SIDEBAR_TOGGLE, "Plegar la barra lateral")
            .icon(Icon::Layout)
            .keywords("sidebar iconos colapsar"),
        ActionEntry::new(id::FULLSCREEN, "Pantalla completa").icon(Icon::Maximize),
    ]
}

/// The palette's actions: the host's, one per right-panel provider, each with the shortcut it
/// has **now** (`overrides` is `[keybindings]`; an unbound or clashing action shows none).
/// The panel whose command an action belongs to, if any. A disabled panel's action is hidden from
/// the palette (its provider is not registered either).
fn action_panel(action: &str) -> Option<&'static str> {
    use store::config::panel_ids as p;
    Some(match action {
        id::LAYOUT_TOGGLE => p::LAYOUT,
        id::REVIEW_OPEN => p::REVIEW,
        id::GIT_HISTORY | id::GIT_REPOS => p::GIT,
        id::PORT_FREE => p::PROCS,
        id::ENV_REVIEW => p::ENV,
        id::LAUNCHER_OPEN | id::LAUNCHER_PICK => p::LAUNCHER,
        id::ATTENTION_NEXT => p::ATTENTION,
        id::AGENTMAP_OPEN | id::AGENTMAP_CLEANUP => p::AGENTMAP,
        id::SETTINGS_OPEN => p::SETTINGS,
        ui_notes::ACTION_QUICK => p::NOTES,
        _ => return None,
    })
}

/// Panels that already have an action of their own ("Git: ver historial", "Nota rápida…", the
/// map's action...). The generic «Panel: …» entries leave them out: two ways to the same panel
/// would only add noise.
fn panels_with_own_action() -> std::collections::HashSet<&'static str> {
    base_actions()
        .iter()
        .filter_map(|e| action_panel(&e.id))
        .collect()
}

/// [`palette_actions`] with every panel on (tests and hosts with no `[panels]`).
#[cfg_attr(not(test), allow(dead_code))]
pub fn palette_actions(
    overrides: &std::collections::BTreeMap<String, String>,
    cx: &gpui::App,
) -> Vec<ActionEntry> {
    palette_actions_for(&store::config::Panels::all_enabled(), overrides, cx)
}

pub fn palette_actions_for(
    panels: &store::config::Panels,
    overrides: &std::collections::BTreeMap<String, String>,
    cx: &gpui::App,
) -> Vec<ActionEntry> {
    let mut actions: Vec<ActionEntry> = base_actions()
        .into_iter()
        .filter(|e| action_panel(&e.id).is_none_or(|id| panels.enabled(id)))
        .map(|mut e| {
            e.shortcut = crate::keybindings::shortcut_label(overrides, &e.id).map(Into::into);
            e
        })
        .collect();
    // the teams read when the user asked to send to one
    for name in crate::app_shell::team_names() {
        actions.push(
            ActionEntry::new(
                format!("{}{name}", crate::app_shell::TEAM_RUN_PREFIX),
                format!("Enviar al equipo: {name}"),
            )
            .icon(Icon::Delegate)
            .keywords("equipo roles tarea"),
        );
    }
    if panels.enabled(store::config::panel_ids::LAUNCHER)
        && let Ok(g) = LAUNCHER_ENTRIES.lock()
    {
        actions.extend(g.iter().cloned());
    }
    for action in ui_viewer::OpenAction::ALL {
        actions.push(
            ActionEntry::new(
                format!("{}{}", id::FILE_PREFIX, action.id()),
                format!("Archivo activo: {}", action.label()),
            )
            .icon(action.icon())
            .keywords("archivo abrir navegador vista previa programa"),
        );
    }
    if let Some(reg) = cx.try_global::<panel_api::PanelRegistry>() {
        let own_action = panels_with_own_action();
        // Every registered panel (whatever zone it allows: the palette hides nothing the user
        // could open), except the ones that already have a command above.
        for p in reg.all() {
            let id = p.id();
            if own_action.contains(id.as_str()) {
                continue;
            }
            actions.push(
                ActionEntry::new(
                    format!("{}{}", id::PANEL_PREFIX, id.as_str()),
                    format!("Panel: {}", p.title()),
                )
                .icon(p.icon())
                .keywords(format!(
                    "panel paneles abrir mostrar ventana {} {}",
                    id.as_str(),
                    p.title().to_lowercase()
                )),
            );
        }
    }
    actions
}

/// A PowerShell single-quoted literal (`'it''s'`).
pub fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// `Set-Location -LiteralPath '<dir>'`, the line that changes directory in PowerShell.
pub fn cd_line(dir: &Path) -> String {
    format!(
        "Set-Location -LiteralPath {}",
        ps_quote(&dir.to_string_lossy())
    )
}

/// `git -C <cwd> ...` when `cwd` is not where the terminal already is: runs the panel's command in
/// its worktree without changing the shell's directory. Anything but `git` is left alone.
pub fn with_dash_c(argv: &[String], cwd: &Path, terminal_cwd: Option<&Path>) -> Vec<String> {
    let same = terminal_cwd
        .is_some_and(|t| crate::paths::is_within(t, cwd) && crate::paths::is_within(cwd, t));
    match argv.split_first() {
        Some((git, rest)) if git == "git" && !same => {
            let mut out = vec![
                git.clone(),
                "-C".to_string(),
                cwd.to_string_lossy().into_owned(),
            ];
            out.extend_from_slice(rest);
            out
        }
        _ => argv.to_vec(),
    }
}

/// A shell line for an argv: arguments that need it are quoted.
pub fn shell_line(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            if !a.is_empty()
                && a.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./:=@\\".contains(c))
            {
                a.clone()
            } else {
                ps_quote(a)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(ps_quote("it's"), "'it''s'");
        assert_eq!(
            cd_line(Path::new("C:\\a b\\o'k")),
            "Set-Location -LiteralPath 'C:\\a b\\o''k'"
        );
        let argv = ["git", "commit", "-m", "fix: a b"].map(str::to_string);
        assert_eq!(shell_line(&argv), "git commit -m 'fix: a b'");
        let argv = ["git", "switch", "feature/x"].map(str::to_string);
        assert_eq!(shell_line(&argv), "git switch feature/x");
    }

    #[test]
    fn git_commands_target_their_worktree() {
        let argv = ["git", "commit", "-m", "x"].map(str::to_string);
        let there = with_dash_c(&argv, Path::new(r"C:\repo"), Some(Path::new(r"C:\other")));
        assert_eq!(&there[..3], ["git", "-C", r"C:\repo"]);
        assert_eq!(there.len(), 6);
        let here = with_dash_c(&argv, Path::new(r"C:\repo"), Some(Path::new(r"C:\repo")));
        assert_eq!(here, argv);
        let not_git = ["dotnet", "build"].map(str::to_string);
        assert_eq!(with_dash_c(&not_git, Path::new(r"C:\repo"), None), not_git);
    }

    #[gpui::test]
    fn a_disabled_panel_hides_its_commands(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let overrides = std::collections::BTreeMap::new();
            let minimal = store::config::Panels::minimal();
            let ids: Vec<String> = palette_actions_for(&minimal, &overrides, cx)
                .into_iter()
                .map(|a| a.id.to_string())
                .collect();
            for hidden in [
                id::GIT_HISTORY,
                id::GIT_REPOS,
                id::PORT_FREE,
                id::ENV_REVIEW,
                id::LAUNCHER_OPEN,
                id::LAUNCHER_PICK,
                id::ATTENTION_NEXT,
                id::AGENTMAP_OPEN,
                id::AGENTMAP_CLEANUP,
                id::LAYOUT_TOGGLE,
                id::REVIEW_OPEN,
                ui_notes::ACTION_QUICK,
            ] {
                assert!(!ids.iter().any(|i| i == hidden), "{hidden} is hidden");
            }
            assert!(ids.iter().any(|i| i == id::TAB_NEW), "core actions stay");

            let all = store::config::Panels::all_enabled();
            let ids: Vec<String> = palette_actions_for(&all, &overrides, cx)
                .into_iter()
                .map(|a| a.id.to_string())
                .collect();
            for shown in [id::GIT_HISTORY, id::PORT_FREE, id::LAYOUT_TOGGLE] {
                assert!(ids.iter().any(|i| i == shown), "{shown} is listed");
            }
        });
    }

    #[test]
    fn the_launcher_picker_lists_the_project_then_the_globals() {
        let job = |id: u64, name: &str, project: Option<&str>| ui_launcher::Launcher {
            id,
            name: name.into(),
            command: format!("run {name}"),
            project: project.map(Into::into),
            ..Default::default()
        };
        let items = [
            job(1, "otro", Some(r"C:\other")),
            job(2, "tunel", None),
            job(3, "web", Some(r"C:\repo")),
        ];
        let titles = |root: Option<&str>| -> Vec<String> {
            launcher_entries(&items, root.map(Path::new))
                .into_iter()
                .map(|e| format!("{}={}", e.id, e.title))
                .collect()
        };
        assert_eq!(
            titles(Some(r"c:/repo/")),
            [
                "launcher.run:3=Lanzador: web",
                "launcher.run:2=Lanzador: tunel"
            ]
        );
        assert_eq!(titles(None), ["launcher.run:2=Lanzador: tunel"]);
    }

    #[test]
    fn actions_have_unique_ids() {
        let a = base_actions();
        for (i, x) in a.iter().enumerate() {
            assert!(a.iter().skip(i + 1).all(|y| y.id != x.id), "{}", x.id);
        }
    }

    #[gpui::test]
    fn palette_lists_panels_even_outside_the_right_zone(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        use panel_api::{PanelCtx, PanelId, PanelProvider, PanelZone};
        use ui_kit::Icon;

        struct Body;
        impl gpui::Render for Body {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                gpui::div()
            }
        }

        /// The brief's case: a panel that may live in the sidebar or the main area, never on the
        /// right. It still has to be listed (and openable) from the palette.
        struct SideMain;
        impl PanelProvider for SideMain {
            fn id(&self) -> PanelId {
                PanelId::new("side-main")
            }
            fn title(&self) -> gpui::SharedString {
                "Solo lateral".into()
            }
            fn icon(&self) -> Icon {
                Icon::Note
            }
            fn allowed_zones(&self) -> &'static [PanelZone] {
                &[PanelZone::Sidebar, PanelZone::Main]
            }
            fn build(
                &self,
                _: PanelCtx,
                _: &mut gpui::Window,
                cx: &mut gpui::App,
            ) -> gpui::AnyView {
                cx.new(|_| Body).into()
            }
        }

        /// A panel with its own command (the map): the generic entry must not duplicate it.
        struct OwnAction;
        impl PanelProvider for OwnAction {
            fn id(&self) -> PanelId {
                PanelId::new(ui_agentmap::PANEL_ID)
            }
            fn title(&self) -> gpui::SharedString {
                "Mapa".into()
            }
            fn icon(&self) -> Icon {
                ui_agentmap::MAP_ICON
            }
            fn allowed_zones(&self) -> &'static [PanelZone] {
                &[PanelZone::Sidebar, PanelZone::Main]
            }
            fn build(
                &self,
                _: PanelCtx,
                _: &mut gpui::Window,
                cx: &mut gpui::App,
            ) -> gpui::AnyView {
                cx.new(|_| Body).into()
            }
        }

        cx.update(|cx| {
            let mut registry = panel_api::PanelRegistry::default();
            registry.register(SideMain);
            registry.register(OwnAction);
            cx.set_global(registry);
            let ids: Vec<String> = palette_actions_for(
                &store::config::Panels::all_enabled(),
                &Default::default(),
                cx,
            )
            .into_iter()
            .map(|a| a.id.to_string())
            .collect();
            assert!(
                ids.iter().any(|i| i == "panel.side-main"),
                "a Sidebar/Main-only panel is listed: {ids:?}"
            );
            assert!(
                !ids.iter().any(|i| i == "panel.agentmap"),
                "the map keeps only its own action"
            );
        });
    }
}
