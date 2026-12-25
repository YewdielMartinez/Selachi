//! The data model: servers as discovered from the agents' config files and the result of
//! inspecting one. **Secrets never enter this model**: only the *names* of env variables and
//! headers are kept (the values are read to find the keys and dropped right away).

use std::path::PathBuf;

/// The agent whose config file declared a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Agent {
    ClaudeCode,
    Codex,
    Opencode,
    Gemini,
    /// A server that Selachi itself offers (managed in the MCP panel).
    Selachi,
}

impl Agent {
    /// Human name for the UI.
    pub fn label(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Opencode => "opencode",
            Agent::Gemini => "Gemini",
            Agent::Selachi => "Selachi",
        }
    }
}

/// Where a server was declared: which agent, which file and, when the file describes several
/// projects, which project entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct McpSource {
    pub agent: Agent,
    pub file: PathBuf,
    /// Project folder for per-project entries (`.claude.json` `projects`); `None` for global ones.
    pub project: Option<PathBuf>,
}

impl McpSource {
    pub fn new(agent: Agent, file: PathBuf, project: Option<PathBuf>) -> Self {
        Self {
            agent,
            file,
            project,
        }
    }
}

/// How the process/endpoint is reached. Env and header **values** are intentionally absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transport {
    Stdio { command: String, args: Vec<String> },
    Http { url: String },
}

impl Transport {
    /// Short tag for a row ("stdio" / "http").
    pub fn label(&self) -> &'static str {
        match self {
            Transport::Stdio { .. } => "stdio",
            Transport::Http { .. } => "http",
        }
    }

    /// One-line summary without secrets: the command and its args, or the URL.
    pub fn summary(&self) -> String {
        match self {
            Transport::Stdio { command, args } => {
                if args.is_empty() {
                    command.clone()
                } else {
                    format!("{command} {}", args.join(" "))
                }
            }
            Transport::Http { url } => url.clone(),
        }
    }
}

/// A built-in server Selachi offers in the MCP panel and can register for the agents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedKind {
    /// `Dronte (bases de datos)`: `<dronte.exe> --mcp`.
    Dronte,
    /// `Quetzal (tareas y notas)`: `<quetzal.exe> --mcp`.
    Quetzal,
}

/// Management state of a built-in server. `enabled` is off by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManagedServer {
    pub kind: ManagedKind,
    pub enabled: bool,
}

/// One configured MCP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    pub source: McpSource,
    pub transport: Transport,
    /// Names of the env variables the declaration references. Never the values.
    pub env_keys: Vec<String>,
    /// Names of the HTTP headers the declaration references. Never the values.
    pub header_keys: Vec<String>,
    /// `Some` for the servers Selachi offers itself (the panel shows their switch).
    pub managed: Option<ManagedServer>,
}

impl McpServer {
    /// Stable identity for the session: the file, the project entry and the server name.
    pub fn key(&self) -> String {
        format!(
            "{}::{}::{}",
            self.source.file.display(),
            self.source
                .project
                .as_ref()
                .map_or_else(String::new, |p| p.display().to_string()),
            self.name
        )
    }
}

/// One parameter of a tool, taken from its `inputSchema`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamInfo {
    pub name: String,
    pub type_name: String,
    pub required: bool,
}

/// One tool exposed by a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolInfo {
    pub name: String,
    pub description: Option<String>,
    pub params: Vec<ParamInfo>,
}

/// What an inspection learned. Prompts and resources are only listed when the server advertises
/// the capability.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inspection {
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub instructions: Option<String>,
    pub tools: Vec<ToolInfo>,
    pub prompts: Vec<String>,
    pub resources: Vec<String>,
}

/// Why an inspection failed. A login wall is kept apart from a plain error for the UI status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InspectError {
    RequiresLogin(String),
    Failed(String),
}

impl std::fmt::Display for InspectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InspectError::RequiresLogin(message) | InspectError::Failed(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for InspectError {}

/// Folders to look at. `home` is `None` only when the system does not expose one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscoveryPaths {
    pub home: Option<PathBuf>,
    pub project_root: Option<PathBuf>,
    /// `%LOCALAPPDATA%` (where Dronte's installer puts `dronte.exe`), if known.
    pub local_app_data: Option<PathBuf>,
    /// «Ruta de Dronte» setting (`[dronte] path`), if set.
    pub dronte_path: Option<PathBuf>,
    /// Whether the Dronte MCP switch is on (off by default).
    pub dronte_enabled: bool,
    /// «Ruta de Quetzal», when set.
    pub quetzal_path: Option<PathBuf>,
    /// Whether the Quetzal MCP switch is on (off by default).
    pub quetzal_enabled: bool,
}

impl DiscoveryPaths {
    pub fn new(home: Option<PathBuf>, project_root: Option<PathBuf>) -> Self {
        Self {
            home,
            project_root,
            local_app_data: None,
            dronte_path: None,
            dronte_enabled: false,
            quetzal_path: None,
            quetzal_enabled: false,
        }
    }

    /// [`DiscoveryPaths::with_dronte`] for Quetzal. Its default folder hangs from the same
    /// `local_app_data`.
    pub fn with_quetzal(mut self, path: Option<PathBuf>, enabled: bool) -> Self {
        self.quetzal_path = path;
        self.quetzal_enabled = enabled;
        self
    }

    /// Adds the Dronte lookup inputs: the configured executable path, whether its MCP server is
    /// enabled, and the local app data folder (`%LOCALAPPDATA%`).
    pub fn with_dronte(
        mut self,
        dronte_path: Option<PathBuf>,
        dronte_enabled: bool,
        local_app_data: Option<PathBuf>,
    ) -> Self {
        self.dronte_path = dronte_path;
        self.dronte_enabled = dronte_enabled;
        self.local_app_data = local_app_data;
        self
    }

    /// The real user folders: `USERPROFILE` (Windows) or `HOME`, plus the project root passed by
    /// the host.
    pub fn from_env(project_root: Option<PathBuf>) -> Self {
        let mut paths = Self::new(default_home(), project_root);
        paths.local_app_data = default_local_app_data();
        paths
    }
}

/// The user's home folder, if it exists.
pub fn default_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// `%LOCALAPPDATA%` on Windows, if it is set.
pub fn default_local_app_data() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}
