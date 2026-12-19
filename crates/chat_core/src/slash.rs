//! What the composer does with a message that starts with `/`.
//!
//! The agents answer slash commands in different ways, and the chat must never send one that is
//! bound to fail (the user saw the CLI's "isn't available in this environment" as an error row):
//!
//! | Agent | Real behaviour |
//! |---|---|
//! | Claude Code (`-p` stream-json) | `/compact`, `/context`, `/cost`, custom commands and skills run when sent as the user message text. The ones that open a TUI panel (`/mcp`, `/config`, `/model`, `/permissions`, `/remote-control`...) answer "isn't available in this environment". Selachi gives `/mcp`, `/context`, modes and `/model` a native answer (control requests `mcp_status`, `get_context_usage`, `set_permission_mode`) |
//! | ACP agents | the commands of `available_commands_update` are sent as plain text; there is no control channel for MCP or context queries |
//! | Codex app-server | no slash commands in the protocol: every `/x` is plain text for the model (the palette is empty) |
//!
//! [`classify`] is pure: the runtime / UI act on the returned [`SlashAction`].

use agents_driver::{commands, AgentKind};

use crate::state::AgentInfo;

/// What a native command opens or does inside Selachi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Native {
    /// `/mcp`: the MCP servers popover (and an `mcp_status` request).
    Mcp,
    /// `/context`: the context usage popover (and a `get_context_usage` request).
    Context,
    /// `/mode`, `/permissions`, `/plan`: the mode picker.
    Mode,
    /// `/model`: the model picker.
    Model,
    /// `/reload-skills`: drop the cached skills and commands and read the disk again.
    Reload,
    /// `/plans`, `/planes`: the panel with the plans of this chat and of every thread.
    Plans,
}

/// The decision for one composer line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashAction {
    /// Not a slash command (or a path like `/usr/bin`): send as written.
    Send,
    /// The agent runs it: send the text as written.
    Agent,
    /// Answered by Selachi's own UI.
    Native(Native),
    /// Do not send: a local note explains why it cannot work here.
    Unavailable(String),
}

/// The command name of `text` (`/compact foo` gives `compact`), `None` when it is not one: it must
/// start with `/` followed by a letter and the name has no further `/` (so `/usr/bin` is text).
pub fn command_name(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix('/')?;
    let name = rest.split_whitespace().next().unwrap_or("");
    if name.is_empty() || name.contains('/') || !name.starts_with(|c: char| c.is_alphabetic()) {
        return None;
    }
    Some(name)
}

/// Decide what to do with `text` for a thread of `agent` (`info`: what the live agent reported;
/// `AgentInfo::default()` for a thread that has not started).
pub fn classify(text: &str, agent: &AgentKind, info: &AgentInfo) -> SlashAction {
    let Some(name) = command_name(text) else {
        return SlashAction::Send;
    };
    let known = info.commands.iter().any(|c| c.name == name);
    // Selachi's own: it answers for every agent, the agent never sees it.
    if name == commands::RELOAD_COMMAND {
        return SlashAction::Native(Native::Reload);
    }
    if matches!(name, "plans" | "planes") {
        return SlashAction::Native(Native::Plans);
    }
    match agent {
        AgentKind::ClaudeCode => {
            match name {
                "mcp" => return SlashAction::Native(Native::Mcp),
                "context" => return SlashAction::Native(Native::Context),
                "permissions" | "mode" | "plan" => return SlashAction::Native(Native::Mode),
                "model" => return SlashAction::Native(Native::Model),
                "remote-control" | "rc" => return SlashAction::Unavailable(REMOTE_CONTROL.into()),
                _ => {}
            }
            if info.terminal_only.iter().any(|n| n == name)
                || (!known && commands::is_interactive_only(name))
            {
                return SlashAction::Unavailable(format!(
                    "/{name} abre un panel interactivo de Claude Code y no funciona en el chat. \
                     Úsalo en una pestaña de terminal con `claude`."
                ));
            }
            SlashAction::Agent
        }
        AgentKind::Codex => SlashAction::Send,
        AgentKind::OpenCode | AgentKind::Acp { .. } => {
            match name {
                "mode" | "plan" => return SlashAction::Native(Native::Mode),
                "model" => return SlashAction::Native(Native::Model),
                _ => {}
            }
            // An agent that lists its commands: an unknown one would just be sent to the model.
            if !info.commands.is_empty() && !known {
                return SlashAction::Unavailable(format!(
                    "El agente no tiene el comando /{name}. Escribe / para ver los disponibles."
                ));
            }
            SlashAction::Agent
        }
    }
}

/// Why Remote Control is not offered (Claude Code 2.1.312).
pub const REMOTE_CONTROL: &str = "Remote Control (/remote-control) no está disponible en el \
chat: Claude Code solo lo ofrece en su terminal interactiva (en modo stream-json responde \"isn't \
available in this environment\"). Ábrelo en una pestaña de terminal con `claude`.";

/// Why a part of the chat info panel is greyed out for `agent`, `None` when it is available.
pub fn why_disabled(agent: &AgentKind, what: Feature) -> Option<&'static str> {
    match (agent, what) {
        (AgentKind::ClaudeCode, Feature::Mcp | Feature::ContextDetail | Feature::LiveMode) => None,
        (AgentKind::ClaudeCode, Feature::RemoteControl) => Some(
            "Claude Code solo ofrece Remote Control en su terminal interactiva, no en el modo del chat.",
        ),
        (AgentKind::Codex, Feature::Mcp) => Some(
            "El app-server de Codex no informa de sus servidores MCP al chat; se gestionan con `codex mcp`.",
        ),
        (AgentKind::Codex, Feature::LiveMode) => {
            Some("Codex fija el modo (aprobaciones y sandbox) al iniciar; el cambio aplica al reiniciar el hilo.")
        }
        (AgentKind::Codex, Feature::ContextDetail) => {
            Some("Codex solo informa del total de tokens y de la ventana, sin desglose.")
        }
        (_, Feature::RemoteControl) => Some("Este agente no tiene Remote Control."),
        (_, Feature::Mcp) => Some("Este agente (ACP) no informa de sus servidores MCP al chat."),
        (_, Feature::ContextDetail) => Some("Este agente solo informa del uso total de contexto."),
        (_, Feature::LiveMode) => None,
    }
}

/// A part of the chat info panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    Mcp,
    ContextDetail,
    LiveMode,
    RemoteControl,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AgentInfo;
    use agents_driver::{CommandOrigin, SlashCommand};

    fn state(_agent: AgentKind) -> AgentInfo {
        AgentInfo::default()
    }

    #[test]
    fn names() {
        assert_eq!(command_name("/compact now"), Some("compact"));
        assert_eq!(command_name("  /git:sync"), Some("git:sync"));
        assert_eq!(command_name("/usr/bin/env"), None);
        assert_eq!(command_name("/ "), None);
        assert_eq!(command_name("hola /x"), None);
        assert_eq!(command_name("/1"), None);
    }

    #[test]
    fn claude_routes_native_agent_and_unavailable() {
        let st = state(AgentKind::ClaudeCode);
        let c = |t: &str| classify(t, &AgentKind::ClaudeCode, &st);
        assert_eq!(c("/mcp"), SlashAction::Native(Native::Mcp));
        assert_eq!(c("/context"), SlashAction::Native(Native::Context));
        assert_eq!(c("/permissions"), SlashAction::Native(Native::Mode));
        assert!(
            matches!(c("/remote-control"), SlashAction::Unavailable(m) if m.contains("Remote Control"))
        );
        assert!(matches!(c("/login"), SlashAction::Unavailable(_)));
        assert_eq!(c("/compact"), SlashAction::Agent);
        assert_eq!(c("/my-skill do it"), SlashAction::Agent);
        assert_eq!(c("fix /etc/hosts"), SlashAction::Send);
    }

    #[test]
    fn the_agents_own_terminal_only_list_wins() {
        let mut st = state(AgentKind::ClaudeCode);
        st.terminal_only = vec!["color".into()];
        assert!(matches!(
            classify("/color", &AgentKind::ClaudeCode, &st),
            SlashAction::Unavailable(_)
        ));
    }

    #[test]
    fn acp_unknown_commands_are_not_sent_once_the_list_is_known() {
        let agent = AgentKind::OpenCode;
        let mut st = state(agent.clone());
        assert_eq!(classify("/foo", &agent, &st), SlashAction::Agent);
        st.commands = vec![SlashCommand::new("init", "", CommandOrigin::Custom)];
        assert_eq!(classify("/init", &agent, &st), SlashAction::Agent);
        assert!(matches!(
            classify("/foo", &agent, &st),
            SlashAction::Unavailable(_)
        ));
    }

    #[test]
    fn reload_skills_is_answered_locally_for_every_agent() {
        for agent in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::OpenCode] {
            let st = state(agent.clone());
            assert_eq!(
                classify("/reload-skills", &agent, &st),
                SlashAction::Native(Native::Reload)
            );
        }
    }

    #[test]
    fn plans_and_planes_open_the_plans_panel_for_every_agent() {
        for agent in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::OpenCode] {
            let st = state(agent.clone());
            for text in ["/plans", "/planes"] {
                assert_eq!(
                    classify(text, &agent, &st),
                    SlashAction::Native(Native::Plans)
                );
            }
        }
    }

    #[test]
    fn codex_sends_everything() {
        let st = state(AgentKind::Codex);
        assert_eq!(
            classify("/review", &AgentKind::Codex, &st),
            SlashAction::Send
        );
    }
}
