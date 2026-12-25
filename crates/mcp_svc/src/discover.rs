//! Discovery of MCP server declarations in the agents' config files.
//!
//! Only files that exist are opened, and a malformed file is skipped without failing the rest.
//! The parsers are deliberately tolerant about the small differences between agents (command as
//! a string or an array, `env` vs `environment`, `url` vs `httpUrl`, TOML vs JSON).
//!
//! Env/header **values** are never copied into the model — only their keys.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::managed;
use crate::model::{Agent, DiscoveryPaths, McpServer, McpSource, Transport};

/// Every configured server, sorted by file, project entry and name. No file is created or
/// modified.
pub fn discover(paths: &DiscoveryPaths) -> Vec<McpServer> {
    let mut out = Vec::new();

    if let Some(project) = &paths.project_root {
        let file = project.join(".mcp.json");
        if let Some(value) = read_json(&file) {
            let source = McpSource::new(Agent::ClaudeCode, file, Some(project.clone()));
            out.extend(json_servers(value.get("mcpServers"), &source));
        }
    }

    if let Some(home) = &paths.home {
        let claude = home.join(".claude.json");
        if let Some(value) = read_json(&claude) {
            let global = McpSource::new(Agent::ClaudeCode, claude.clone(), None);
            out.extend(json_servers(value.get("mcpServers"), &global));
            if let Some(projects) = value.get("projects").and_then(Value::as_object) {
                for (path, entry) in projects {
                    let source = McpSource::new(
                        Agent::ClaudeCode,
                        claude.clone(),
                        Some(PathBuf::from(path)),
                    );
                    out.extend(json_servers(entry.get("mcpServers"), &source));
                }
            }
        }

        let codex = home.join(".codex").join("config.toml");
        out.extend(codex_servers(&codex));

        let opencode = home.join(".config").join("opencode").join("opencode.json");
        if let Some(value) = read_json(&opencode) {
            let source = McpSource::new(Agent::Opencode, opencode, None);
            out.extend(json_servers(value.get("mcp"), &source));
        }

        let gemini = home.join(".gemini").join("settings.json");
        if let Some(value) = read_json(&gemini) {
            let source = McpSource::new(Agent::Gemini, gemini, None);
            out.extend(json_servers(value.get("mcpServers"), &source));
        }
    }

    if let Some(dronte) = managed::dronte_server(paths) {
        out.push(dronte);
    }
    if let Some(quetzal) = managed::quetzal_server(paths) {
        out.push(quetzal);
    }

    out.sort_by(|a, b| {
        a.source
            .file
            .cmp(&b.source.file)
            .then_with(|| a.source.project.cmp(&b.source.project))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn json_servers(node: Option<&Value>, source: &McpSource) -> Vec<McpServer> {
    let Some(table) = node.and_then(Value::as_object) else {
        return Vec::new();
    };
    table
        .iter()
        .filter_map(|(name, value)| json_server(name, value, source))
        .collect()
}

fn json_server(name: &str, value: &Value, source: &McpSource) -> Option<McpServer> {
    let object = value.as_object()?;
    if object.get("enabled").and_then(Value::as_bool) == Some(false)
        || object.get("disabled").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }

    let transport = json_transport(object)?;
    let mut env_keys = Vec::new();
    merge_keys(&mut env_keys, object.get("env"));
    merge_keys(&mut env_keys, object.get("environment"));
    if let Some(var) = object.get("bearer_token_env_var").and_then(Value::as_str) {
        env_keys.push(var.to_string());
    }
    let mut header_keys = Vec::new();
    merge_keys(&mut header_keys, object.get("headers"));
    merge_keys(&mut header_keys, object.get("http_headers"));
    merge_keys(&mut header_keys, object.get("env_http_headers"));

    Some(McpServer {
        name: name.to_string(),
        source: source.clone(),
        transport,
        env_keys: sorted_unique(env_keys),
        header_keys: sorted_unique(header_keys),
        managed: None,
    })
}

fn json_transport(object: &serde_json::Map<String, Value>) -> Option<Transport> {
    if let Some(command) = object.get("command") {
        if let Some(command) = command.as_str() {
            return Some(Transport::Stdio {
                command: command.to_string(),
                args: string_array(object.get("args")),
            });
        }
        if let Some(command) = command.as_array() {
            let mut parts = command.iter().filter_map(Value::as_str);
            let command = parts.next()?.to_string();
            return Some(Transport::Stdio {
                command,
                args: parts.map(str::to_string).collect(),
            });
        }
    }
    object
        .get("url")
        .or_else(|| object.get("httpUrl"))
        .and_then(Value::as_str)
        .map(|url| Transport::Http {
            url: url.to_string(),
        })
}

fn string_array(node: Option<&Value>) -> Vec<String> {
    node.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn merge_keys(into: &mut Vec<String>, node: Option<&Value>) {
    if let Some(table) = node.and_then(Value::as_object) {
        into.extend(table.keys().cloned());
    }
}

fn codex_servers(path: &Path) -> Vec<McpServer> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = text.parse::<toml::Value>() else {
        return Vec::new();
    };
    let Some(table) = value.get("mcp_servers").and_then(toml::Value::as_table) else {
        return Vec::new();
    };
    let source = McpSource::new(Agent::Codex, path.to_path_buf(), None);
    table
        .iter()
        .filter_map(|(name, value)| codex_server(name, value, &source))
        .collect()
}

fn codex_server(name: &str, value: &toml::Value, source: &McpSource) -> Option<McpServer> {
    let object = value.as_table()?;
    if object.get("enabled").and_then(toml::Value::as_bool) == Some(false) {
        return None;
    }

    let transport = if let Some(command) = object.get("command").and_then(toml::Value::as_str) {
        Transport::Stdio {
            command: command.to_string(),
            args: object
                .get("args")
                .and_then(toml::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(toml::Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
        }
    } else {
        let url = object.get("url").and_then(toml::Value::as_str)?;
        Transport::Http {
            url: url.to_string(),
        }
    };

    let mut env_keys = Vec::new();
    if let Some(table) = object.get("env").and_then(toml::Value::as_table) {
        env_keys.extend(table.keys().cloned());
    }
    if let Some(var) = object
        .get("bearer_token_env_var")
        .and_then(toml::Value::as_str)
    {
        env_keys.push(var.to_string());
    }
    let mut header_keys = Vec::new();
    for key in ["headers", "http_headers", "env_http_headers"] {
        if let Some(table) = object.get(key).and_then(toml::Value::as_table) {
            header_keys.extend(table.keys().cloned());
        }
    }

    Some(McpServer {
        name: name.to_string(),
        source: source.clone(),
        transport,
        env_keys: sorted_unique(env_keys),
        header_keys: sorted_unique(header_keys),
        managed: None,
    })
}

fn sorted_unique(mut keys: Vec<String>) -> Vec<String> {
    keys.sort();
    keys.dedup();
    keys
}
