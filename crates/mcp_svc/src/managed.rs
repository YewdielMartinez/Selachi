//! Servers Selachi manages itself (M1): Dronte's and Quetzal's MCP servers (`<app.exe> --mcp`).
//! Both work the same way; what follows about Dronte holds for Quetzal («Ruta de Quetzal»,
//! `%LOCALAPPDATA%\Programs\Quetzal\quetzal.exe`, the `quetzal` entry).
//!
//! Detection only looks at the configured path («Ruta de Dronte») and Dronte's installer folder
//! under `%LOCALAPPDATA%\Programs\Dronte\dronte.exe`; nothing is probed or launched. When the
//! switch in the MCP panel is turned on, the `dronte` entry is written into the global config of
//! every agent that already has one (Claude Code, Codex, opencode, Gemini) and removed when it is
//! turned off. No other entry of those files is changed.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::model::{
    Agent, DiscoveryPaths, ManagedKind, ManagedServer, McpServer, McpSource, Transport,
};

/// Name of the `dronte` entry in the agents' MCP configuration.
pub const DRONTE_SERVER_KEY: &str = "dronte";
/// Label shown in the MCP panel.
pub const DRONTE_DISPLAY_NAME: &str = "Dronte (bases de datos)";
/// Name of the `quetzal` entry in the agents' MCP configuration.
pub const QUETZAL_SERVER_KEY: &str = "quetzal";
/// Label shown in the MCP panel.
pub const QUETZAL_DISPLAY_NAME: &str = "Quetzal (tareas y notas)";
/// Set by Selachi on every chat's agent process: Quetzal signs the agent's claims with it, so two
/// chats never share an identity.
pub const QUETZAL_SESSION_ENV: &str = "QUETZAL_SESSION_ID";

impl ManagedKind {
    /// Name of the entry in the agents' configuration.
    pub fn server_key(self) -> &'static str {
        match self {
            ManagedKind::Dronte => DRONTE_SERVER_KEY,
            ManagedKind::Quetzal => QUETZAL_SERVER_KEY,
        }
    }

    /// Label shown in the MCP panel.
    pub fn display_name(self) -> &'static str {
        match self {
            ManagedKind::Dronte => DRONTE_DISPLAY_NAME,
            ManagedKind::Quetzal => QUETZAL_DISPLAY_NAME,
        }
    }

    /// Installer folder under `%LOCALAPPDATA%\Programs` and executable name.
    fn install(self) -> (&'static str, &'static str) {
        match self {
            ManagedKind::Dronte => ("Dronte", "dronte.exe"),
            ManagedKind::Quetzal => ("Quetzal", "quetzal.exe"),
        }
    }
}

/// The Dronte executable, if it is installed: the «Ruta de Dronte» setting when that file exists,
/// else `%LOCALAPPDATA%\Programs\Dronte\dronte.exe`.
pub fn dronte_exe(custom: Option<&Path>, local_app_data: Option<&Path>) -> Option<PathBuf> {
    managed_exe(ManagedKind::Dronte, custom, local_app_data)
}

/// [`dronte_exe`] for Quetzal.
pub fn quetzal_exe(custom: Option<&Path>, local_app_data: Option<&Path>) -> Option<PathBuf> {
    managed_exe(ManagedKind::Quetzal, custom, local_app_data)
}

fn managed_exe(
    kind: ManagedKind,
    custom: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = custom.filter(|p| !p.as_os_str().is_empty())
        && path.is_file()
    {
        return Some(path.to_path_buf());
    }
    let (folder, file) = kind.install();
    let default = local_app_data?.join("Programs").join(folder).join(file);
    default.is_file().then_some(default)
}

/// The managed Dronte server for `paths`, or `None` when Dronte is not installed.
pub fn dronte_server(paths: &DiscoveryPaths) -> Option<McpServer> {
    let exe = dronte_exe(
        paths.dronte_path.as_deref(),
        paths.local_app_data.as_deref(),
    )?;
    Some(server_for(&exe, paths.dronte_enabled))
}

/// The managed Quetzal server for `paths`, or `None` when Quetzal is not installed.
pub fn quetzal_server(paths: &DiscoveryPaths) -> Option<McpServer> {
    let exe = quetzal_exe(
        paths.quetzal_path.as_deref(),
        paths.local_app_data.as_deref(),
    )?;
    Some(managed_row(ManagedKind::Quetzal, &exe, paths.quetzal_enabled))
}

/// Model row of the managed Dronte server (`<exe> --mcp`), disabled by default.
pub fn server_for(exe: &Path, enabled: bool) -> McpServer {
    managed_row(ManagedKind::Dronte, exe, enabled)
}

fn managed_row(kind: ManagedKind, exe: &Path, enabled: bool) -> McpServer {
    McpServer {
        name: kind.display_name().to_string(),
        source: McpSource::new(Agent::Selachi, exe.to_path_buf(), None),
        transport: Transport::Stdio {
            command: exe.display().to_string(),
            args: vec!["--mcp".to_string()],
        },
        env_keys: Vec::new(),
        header_keys: Vec::new(),
        managed: Some(ManagedServer {
            kind,
            enabled,
        }),
    }
}

/// What a registration or its removal touched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegistrationReport {
    /// Config files that were modified.
    pub files: Vec<PathBuf>,
}

/// Registers the MCP server of `kind` in every existing global config under `home` (and the
/// project `.mcp.json` when `project_root` has one). Only files that already exist are touched.
pub fn register_managed(
    kind: ManagedKind,
    home: &Path,
    project_root: Option<&Path>,
    exe: &Path,
) -> Result<RegistrationReport, String> {
    update_configs(kind, home, project_root, Some(exe))
}

/// Removes the entry of `kind` this module wrote. Other entries stay untouched.
pub fn unregister_managed(
    kind: ManagedKind,
    home: &Path,
    project_root: Option<&Path>,
) -> Result<RegistrationReport, String> {
    update_configs(kind, home, project_root, None)
}

/// [`register_managed`] for Dronte.
pub fn register_dronte(
    home: &Path,
    project_root: Option<&Path>,
    exe: &Path,
) -> Result<RegistrationReport, String> {
    register_managed(ManagedKind::Dronte, home, project_root, exe)
}

/// [`unregister_managed`] for Dronte.
pub fn unregister_dronte(
    home: &Path,
    project_root: Option<&Path>,
) -> Result<RegistrationReport, String> {
    unregister_managed(ManagedKind::Dronte, home, project_root)
}

/// Whether the global configuration `agent` reads under `home` declares Quetzal's server.
/// `claude_dir` is the account folder of a Claude chat that does not use the default one.
pub fn quetzal_registered(home: &Path, agent: Agent, claude_dir: Option<&Path>) -> bool {
    let file = match agent {
        Agent::ClaudeCode => claude_dir.unwrap_or(home).join(".claude.json"),
        Agent::Codex => home.join(".codex").join("config.toml"),
        Agent::Opencode => home.join(".config").join("opencode").join("opencode.json"),
        Agent::Gemini => home.join(".gemini").join("settings.json"),
        _ => return false,
    };
    let Ok(text) = std::fs::read_to_string(file) else {
        return false;
    };
    if agent == Agent::Codex {
        let header = format!("[mcp_servers.{QUETZAL_SERVER_KEY}]");
        return text.lines().any(|l| l.trim() == header);
    }
    let table = if agent == Agent::Opencode { "mcp" } else { "mcpServers" };
    serde_json::from_str::<Value>(&text)
        .is_ok_and(|root| root[table].get(QUETZAL_SERVER_KEY).is_some())
}

fn update_configs(
    kind: ManagedKind,
    home: &Path,
    project_root: Option<&Path>,
    exe: Option<&Path>,
) -> Result<RegistrationReport, String> {
    let mut report = RegistrationReport::default();

    let claude = home.join(".claude.json");
    if claude.is_file() {
        update_json_file(&claude, |root| {
            update_json_servers(root, "mcpServers", kind, exe, claude_style)
        })?;
        report.files.push(claude);
    }

    let codex = home.join(".codex").join("config.toml");
    if codex.is_file() {
        update_codex(&codex, kind, exe)?;
        report.files.push(codex);
    }

    let opencode = home.join(".config").join("opencode").join("opencode.json");
    if opencode.is_file() {
        update_json_file(&opencode, |root| {
            update_json_servers(root, "mcp", kind, exe, opencode_style)
        })?;
        report.files.push(opencode);
    }

    let gemini = home.join(".gemini").join("settings.json");
    if gemini.is_file() {
        update_json_file(&gemini, |root| {
            update_json_servers(root, "mcpServers", kind, exe, claude_style)
        })?;
        report.files.push(gemini);
    }

    if let Some(project) = project_root {
        let local = project.join(".mcp.json");
        if local.is_file() {
            update_json_file(&local, |root| {
                update_json_servers(root, "mcpServers", kind, exe, claude_style)
            })?;
            report.files.push(local);
        }
    }

    Ok(report)
}

fn claude_style(exe: &Path) -> Value {
    json!({ "command": exe.display().to_string(), "args": ["--mcp"] })
}

fn opencode_style(exe: &Path) -> Value {
    json!({
        "type": "local",
        "command": [exe.display().to_string(), "--mcp"],
        "enabled": true
    })
}

fn update_json_file(path: &Path, edit: impl FnOnce(&mut Value)) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut root: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    edit(&mut root);
    let out = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    std::fs::write(path, format!("{out}\n")).map_err(|e| format!("{}: {e}", path.display()))
}

fn update_json_servers(
    root: &mut Value,
    table: &str,
    kind: ManagedKind,
    exe: Option<&Path>,
    style: fn(&Path) -> Value,
) {
    let Some(object) = root.as_object_mut() else {
        return;
    };
    if exe.is_none() {
        if let Some(servers) = object.get_mut(table).and_then(Value::as_object_mut) {
            servers.remove(kind.server_key());
        }
        return;
    }
    let servers = object
        .entry(table.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !servers.is_object() {
        *servers = Value::Object(Map::new());
    }
    if let (Some(map), Some(exe)) = (servers.as_object_mut(), exe) {
        map.insert(kind.server_key().to_string(), style(exe));
    }
}

fn codex_section(kind: ManagedKind, exe: &Path) -> String {
    let command = toml_string(&exe.display().to_string());
    let key = kind.server_key();
    // Codex hands an MCP server only the variables it is told to forward.
    let forward = match kind {
        ManagedKind::Quetzal => format!("env_vars = [\"{QUETZAL_SESSION_ENV}\"]\n"),
        ManagedKind::Dronte => String::new(),
    };
    format!("[mcp_servers.{key}]\ncommand = {command}\nargs = [\"--mcp\"]\n{forward}")
}

/// A TOML basic string: JSON string escaping is compatible for the characters paths use.
fn toml_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string())
}

fn update_codex(path: &Path, kind: ManagedKind, exe: Option<&Path>) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let header = format!("[mcp_servers.{}]", kind.server_key());
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    // Drop an existing section of this server (until the next `[` heading).
    if let Some(start) = lines.iter().position(|l| l.trim() == header) {
        let mut end = start + 1;
        while end < lines.len() && !lines[end].trim_start().starts_with('[') {
            end += 1;
        }
        lines.drain(start..end);
        while start > 0
            && start <= lines.len()
            && lines.get(start - 1).is_some_and(|l| l.trim().is_empty())
        {
            lines.remove(start - 1);
            if start == 0 {
                break;
            }
        }
    }
    let mut out = lines.join("\n");
    if let Some(exe) = exe {
        if !out.is_empty() && !out.ends_with("\n") {
            out.push('\n');
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&codex_section(kind, exe));
    } else if !out.is_empty() {
        out.push('\n');
    }
    std::fs::write(path, out).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discover;

    #[test]
    fn dronte_is_detected_from_local_app_data_or_the_setting() {
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("Local");
        let installed = local.join("Programs").join("Dronte").join("dronte.exe");
        assert!(
            dronte_exe(None, Some(&local)).is_none(),
            "not installed yet"
        );
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, "fake").unwrap();
        assert_eq!(dronte_exe(None, Some(&local)), Some(installed.clone()));

        let custom_dir = tmp.path().join("otro");
        std::fs::create_dir_all(&custom_dir).unwrap();
        let custom = custom_dir.join("dronte.exe");
        std::fs::write(&custom, "fake").unwrap();
        assert_eq!(dronte_exe(Some(&custom), Some(&local)), Some(custom));
        // A missing custom path falls back to the installer folder.
        assert_eq!(
            dronte_exe(Some(&custom_dir.join("no.exe")), Some(&local)),
            Some(installed)
        );
    }

    #[test]
    fn discover_shows_dronte_disabled_by_default_and_hides_it_when_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("Local");
        let exe = local.join("Programs").join("Dronte").join("dronte.exe");
        let paths = |enabled| {
            DiscoveryPaths::new(Some(tmp.path().join("home")), None).with_dronte(
                None,
                enabled,
                Some(local.clone()),
            )
        };
        assert!(
            discover(&paths(false))
                .iter()
                .all(|s| s.name != DRONTE_DISPLAY_NAME),
            "without dronte.exe there is no entry"
        );
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "fake").unwrap();
        let servers = discover(&paths(false));
        let dronte = servers
            .iter()
            .find(|s| s.name == DRONTE_DISPLAY_NAME)
            .expect("Dronte entry");
        assert_eq!(dronte.source.agent, Agent::Selachi);
        assert_eq!(
            dronte.transport,
            Transport::Stdio {
                command: exe.display().to_string(),
                args: vec!["--mcp".into()]
            }
        );
        assert_eq!(
            dronte.managed,
            Some(ManagedServer {
                kind: ManagedKind::Dronte,
                enabled: false
            })
        );
        let enabled = discover(&paths(true));
        let on = enabled
            .iter()
            .find(|s| s.name == DRONTE_DISPLAY_NAME)
            .unwrap();
        assert_eq!(on.managed.map(|m| m.enabled), Some(true));
    }

    #[test]
    fn register_and_unregister_only_touch_the_dronte_entry_in_existing_configs() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(home.join(".config").join("opencode")).unwrap();
        std::fs::create_dir_all(home.join(".gemini")).unwrap();
        std::fs::write(
            home.join(".claude.json"),
            r#"{"mcpServers":{"mio":{"command":"x"}},"otra":1}"#,
        )
        .unwrap();
        std::fs::write(
            home.join(".codex").join("config.toml"),
            "model = \"o3\"\n\n[mcp_servers.mio]\ncommand = \"y\"\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".config").join("opencode").join("opencode.json"),
            r#"{"mcp":{"mio":{"type":"local","command":["y"]}}}"#,
        )
        .unwrap();
        std::fs::write(
            home.join(".gemini").join("settings.json"),
            r#"{"mcpServers":{"mio":{"command":"y"}}}"#,
        )
        .unwrap();

        let exe = tmp.path().join("Dronte").join("dronte.exe");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "fake").unwrap();
        let report = register_dronte(&home, None, &exe).unwrap();
        assert_eq!(report.files.len(), 4);
        let paths = DiscoveryPaths::new(Some(home.clone()), None).with_dronte(
            Some(exe.clone()),
            true,
            None,
        );
        let servers = discover(&paths);
        let registered = servers
            .iter()
            .filter(|s| {
                s.source.agent != Agent::Selachi
                    && matches!(
                        &s.transport,
                        Transport::Stdio { command, args }
                            if command == &exe.display().to_string() && args == &vec!["--mcp".to_string()]
                    )
            })
            .count();
        assert_eq!(registered, 4, "{servers:#?}");
        assert!(servers.iter().any(|s| s.name == DRONTE_DISPLAY_NAME));
        // Other entries survive.
        assert!(servers.iter().any(|s| s.name == "mio"));
        let codex = std::fs::read_to_string(home.join(".codex").join("config.toml")).unwrap();
        assert!(codex.contains("model = \"o3\"") && codex.contains("[mcp_servers.mio]"));
        assert_eq!(codex.matches("[mcp_servers.dronte]").count(), 1);

        unregister_dronte(&home, None).unwrap();
        let servers = discover(&paths);
        let registered = servers
            .iter()
            .filter(|s| {
                s.source.agent != Agent::Selachi
                    && matches!(
                        &s.transport,
                        Transport::Stdio { command, args }
                            if command == &exe.display().to_string() && args == &vec!["--mcp".to_string()]
                    )
            })
            .count();
        assert_eq!(registered, 0, "agent entries removed: {servers:#?}");
        assert!(
            servers
                .iter()
                .any(|s| s.name == DRONTE_DISPLAY_NAME && s.managed.is_some()),
            "the managed entry still exists"
        );
        let codex = std::fs::read_to_string(home.join(".codex").join("config.toml")).unwrap();
        assert!(!codex.contains("[mcp_servers.dronte]"));
        let claude: Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".claude.json")).unwrap())
                .unwrap();
        assert!(claude["mcpServers"].get("dronte").is_none());
        assert_eq!(claude["otra"], json!(1));
    }
}
