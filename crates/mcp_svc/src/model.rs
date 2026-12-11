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
}

impl Agent {
    /// Human name for the UI.
    pub fn label(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Opencode => "opencode",
            Agent::Gemini => "Gemini",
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
    Stdio {
        command: String,
        args: Vec<String>,
    },
    Http {
        url: String,
    },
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
}

impl DiscoveryPaths {
    pub fn new(home: Option<PathBuf>, project_root: Option<PathBuf>) -> Self {
        Self {
            home,
            project_root,
        }
    }

    /// The real user folders: `USERPROFILE` (Windows) or `HOME`, plus the project root passed by
    /// the host.
    pub fn from_env(project_root: Option<PathBuf>) -> Self {
        Self::new(default_home(), project_root)
    }
}

/// The user's home folder, if it exists.
pub fn default_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}
