//! Which Claude account a delegated Claude run uses (`CLAUDE_CONFIG_DIR` of its thread).
//!
//! A run inherits the account of the chat that delegated it, so the child bills and logs in as
//! its parent. Without a parent chat (a terminal or script) the account is the one in the
//! caller's own `CLAUDE_CONFIG_DIR`, else the one new chats use (`[agents] active_claude_account`
//! of `config.toml`), else the default `~/.claude` (`None`).

use std::path::Path;

/// The account folder of a delegated Claude run, first match wins: the parent chat's (`parent`:
/// `Some` when that chat exists, holding its own folder, `None` for the default account), the
/// caller's `CLAUDE_CONFIG_DIR`, then `active` (the configured active account's folder).
pub fn pick_config_dir(
    parent: Option<Option<String>>,
    env: Option<&str>,
    active: Option<String>,
) -> Option<String> {
    let clean = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    if let Some(dir) = parent {
        return dir.as_deref().and_then(clean);
    }
    env.and_then(clean)
        .or_else(|| active.as_deref().and_then(clean))
}

/// The folder of the account `[agents] active_claude_account` names in a `config.toml` text;
/// `None` when it is empty, unknown or the file does not say.
pub fn active_config_dir(config_toml: &str) -> Option<String> {
    let value: toml::Value = config_toml.parse().ok()?;
    let agents = value.get("agents")?;
    let active = agents.get("active_claude_account")?.as_str()?;
    if active.is_empty() {
        return None;
    }
    agents
        .get("claude_accounts")?
        .as_array()?
        .iter()
        .find(|a| a.get("id").and_then(|i| i.as_str()) == Some(active))?
        .get("config_dir")?
        .as_str()
        .map(str::to_string)
}

/// [`active_config_dir`] of `<data_dir>/config.toml`.
pub fn active_config_dir_in(data_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(store::paths::config_path_in(data_dir)).ok()?;
    active_config_dir(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
[agents]
active_claude_account = "work"

[[agents.claude_accounts]]
id = "home"
name = "Home"
config_dir = "C:/h/.claude-home"

[[agents.claude_accounts]]
id = "work"
name = "Work"
config_dir = "C:/h/.claude-work"
"#;

    #[test]
    fn the_active_account_comes_from_the_config() {
        assert_eq!(
            active_config_dir(CONFIG).as_deref(),
            Some("C:/h/.claude-work")
        );
        assert_eq!(
            active_config_dir("[agents]\nactive_claude_account = \"\""),
            None
        );
        assert_eq!(
            active_config_dir("[agents]\nactive_claude_account = \"gone\""),
            None
        );
        assert_eq!(active_config_dir("not toml ["), None);
    }

    #[test]
    fn the_parent_chat_wins_then_the_callers_env_then_the_active_account() {
        let active = || Some("C:/active".to_string());
        // A parent chat on an account: the child follows it, whatever else is set.
        assert_eq!(
            pick_config_dir(Some(Some("C:/parent".into())), Some("C:/env"), active()).as_deref(),
            Some("C:/parent")
        );
        // A parent chat on the default account: the child stays on it (no jump to the active one).
        assert_eq!(pick_config_dir(Some(None), Some("C:/env"), active()), None);
        // No parent chat: the caller's folder, then the active account, then the default.
        assert_eq!(
            pick_config_dir(None, Some(" C:/env "), active()).as_deref(),
            Some("C:/env")
        );
        assert_eq!(
            pick_config_dir(None, Some(""), active()).as_deref(),
            Some("C:/active")
        );
        assert_eq!(pick_config_dir(None, None, None), None);
    }
}
