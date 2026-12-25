//! The standing instruction of chats that have Quetzal's MCP server. Sent once per agent session
//! by `chat_core` (`ChatStoreBuilder::session_note`), and only when the server is really there:
//! switched on, installed and declared in the configuration that agent reads.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agents_driver::AgentKind;
use mcp_svc::Agent;

const NOTE: &str = "<tareas_quetzal>\nTienes las herramientas de tareas de Quetzal (servidor MCP \
«quetzal»). Si el trabajo es grande, divídelo en tareas, toma cada una antes de empezarla y \
termínala con un resumen.\n</tareas_quetzal>";

/// The folders the check reads.
struct Places {
    config: PathBuf,
    home: PathBuf,
    local_app_data: Option<PathBuf>,
}

fn mcp_agent(agent: &AgentKind) -> Option<Agent> {
    match agent {
        AgentKind::ClaudeCode => Some(Agent::ClaudeCode),
        AgentKind::Codex => Some(Agent::Codex),
        AgentKind::OpenCode => Some(Agent::Opencode),
        AgentKind::Acp { command } => command
            .to_ascii_lowercase()
            .contains("gemini")
            .then_some(Agent::Gemini),
    }
}

fn note_at(places: &Places, agent: &AgentKind, claude_dir: Option<&str>) -> Option<&'static str> {
    let quetzal = store::Config::load_or_default_at(&places.config).config.quetzal;
    if !quetzal.mcp_enabled {
        return None;
    }
    let custom = quetzal.path.as_deref().map(str::trim).map(Path::new);
    mcp_svc::quetzal_exe(custom, places.local_app_data.as_deref())?;
    let claude_dir = claude_dir.map(str::trim).filter(|d| !d.is_empty());
    mcp_svc::quetzal_registered(&places.home, mcp_agent(agent)?, claude_dir.map(Path::new))
        .then_some(NOTE)
}

/// For this machine's configuration. Runs on the chat's worker thread.
pub(crate) fn session_note() -> chat_core::SessionNote {
    Arc::new(|agent: &AgentKind, claude_dir: Option<&str>| {
        let places = Places {
            config: store::paths::config_path().ok()?,
            home: std::env::var_os("USERPROFILE").map(PathBuf::from)?,
            local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        };
        note_at(&places, agent, claude_dir).map(str::to_string)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_note_needs_the_switch_the_app_and_the_registration() {
        let tmp = tempfile::tempdir().unwrap();
        let places = Places {
            config: tmp.path().join("config.toml"),
            home: tmp.path().join("home"),
            local_app_data: Some(tmp.path().join("Local")),
        };
        std::fs::create_dir_all(&places.home).unwrap();
        std::fs::write(places.home.join(".claude.json"), "{}").unwrap();
        let exe = tmp
            .path()
            .join("Local")
            .join("Programs")
            .join("Quetzal")
            .join("quetzal.exe");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "fake").unwrap();
        let claude = AgentKind::ClaudeCode;
        let switch = |on: bool| {
            std::fs::write(&places.config, format!("[quetzal]\nmcp_enabled = {on}\n")).unwrap()
        };

        switch(true);
        assert_eq!(note_at(&places, &claude, None), None, "not registered");
        mcp_svc::register_managed(mcp_svc::ManagedKind::Quetzal, &places.home, None, &exe)
            .unwrap();
        assert_eq!(note_at(&places, &claude, None), Some(NOTE));
        assert_eq!(note_at(&places, &claude, Some("  ")), Some(NOTE));
        assert_eq!(note_at(&places, &AgentKind::Codex, None), None, "no codex config");
        switch(false);
        assert_eq!(note_at(&places, &claude, None), None, "switched off");
        switch(true);
        std::fs::remove_file(&exe).unwrap();
        assert_eq!(note_at(&places, &claude, None), None, "uninstalled");
    }
}
