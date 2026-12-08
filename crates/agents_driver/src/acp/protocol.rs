use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::types::*;

pub const PROTOCOL_VERSION: u64 = 1;
/// Largest file `fs/read_text_file` will return.
pub const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;

pub(super) const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub(super) const ERR_INVALID_PARAMS: i64 = -32602;
pub(super) const ERR_INTERNAL: i64 = -32603;
pub(super) const ERR_AUTH_REQUIRED: i64 = -32000;
pub(super) const ERR_NOT_FOUND: i64 = -32002;

/// What a state-machine call produced.
#[derive(Debug, Default)]
pub struct Step {
    pub events: Vec<AgentEvent>,
    /// JSON-RPC messages to write to the agent's stdin.
    pub outgoing: Vec<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Req {
    Initialize,
    OpenSession,
    Setup,
    Prompt,
    /// `session/set_mode` / `session/set_config_option(mode)` asked by the user.
    Mode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Auto {
    Allow,
    /// Refuse on our own; the event says why (`None`: nothing to report).
    Reject(Option<Refusal>),
    Ask,
}

/// An automatic refusal, as reported to the host ([`AgentEvent::PolicyDenied`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Refusal {
    pub(super) command: String,
    pub(super) reason: String,
    pub(super) blocked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PermOption {
    pub(super) id: String,
    pub(super) kind: String,
}

pub(super) struct PendingPermission {
    pub(super) rpc_id: Value,
    pub(super) options: Vec<PermOption>,
    pub(super) paths: Vec<String>,
}

pub(super) struct PendingWrite {
    pub(super) rpc_id: Value,
    pub(super) path: PathBuf,
    pub(super) content: String,
}

pub(super) fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

pub(super) fn id_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// ACP tool kind (`read`, `edit`, `delete`, `move`, `search`, `execute`, `think`, `fetch`,
/// `switch_mode`, `other`) -> [`ToolKind`].
pub fn tool_kind(kind: &str) -> ToolKind {
    match kind {
        "read" => ToolKind::Read,
        "search" => ToolKind::Search,
        "edit" | "delete" | "move" => ToolKind::Edit,
        "execute" => ToolKind::Command,
        "fetch" => ToolKind::Web,
        other => ToolKind::Other(other.to_string()),
    }
}

/// Split a command line into program and arguments. Double quotes group (and are removed);
/// there is no escaping, which is enough for Windows paths.
/// The models of a `session/new` result: `models.availableModels` (`modelId`, `name`) or the
/// `model` config option (`options[]` with `value`, `name`). When the agent also offers a
/// `thought_level` option (Antigravity), the list is the `model` option's base ids with each
/// model's efforts: those `availableModels` ids that are `<base>-<effort>`, or every
/// `thought_level` value when no per-model information exists.
pub fn parse_models(result: &Value) -> Vec<ModelInfo> {
    let plain = |id: &str, label: Option<&str>| ModelInfo {
        id: id.to_string(),
        label: label.filter(|l| !l.is_empty()).unwrap_or(id).to_string(),
        efforts: Vec::new(),
        default_effort: None,
        detail: Default::default(),
    };
    let opts = result.get("configOptions").and_then(Value::as_array);
    let option = |id: &str| opts.and_then(|o| o.iter().find(|o| s(o, "id") == Some(id)));
    let values = |o: &Value| -> Vec<(String, Option<String>)> {
        o.get("options")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| {
                        s(m, "value").map(|v| (v.to_string(), s(m, "name").map(str::to_string)))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let available: Vec<String> = result
        .pointer("/models/availableModels")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| s(m, "modelId").map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if let (Some(model_opt), Some(thought)) = (option("model"), option("thought_level")) {
        let levels: Vec<String> = values(thought).into_iter().map(|(v, _)| v).collect();
        let default = s(thought, "currentValue").map(str::to_string);
        let v: Vec<ModelInfo> = values(model_opt)
            .into_iter()
            .map(|(id, name)| {
                let mut efforts: Vec<String> = available
                    .iter()
                    .filter_map(|a| crate::antigravity::split_effort_suffix(a))
                    .filter(|(base, _)| *base == id)
                    .map(|(_, e)| e.to_string())
                    .collect();
                if efforts.is_empty() && available.is_empty() {
                    efforts = levels.clone();
                }
                efforts.sort_by_key(|e| {
                    EFFORT_LEVELS
                        .iter()
                        .position(|l| l == e)
                        .unwrap_or(usize::MAX)
                });
                let default_effort = default.clone().filter(|d| efforts.contains(d));
                ModelInfo {
                    efforts,
                    default_effort,
                    ..plain(&id, name.as_deref())
                }
            })
            .collect();
        if !v.is_empty() {
            return v;
        }
    }
    if !available.is_empty() {
        let names: Vec<Option<&str>> = result
            .pointer("/models/availableModels")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter(|m| s(m, "modelId").is_some())
                    .map(|m| s(m, "name"))
                    .collect()
            })
            .unwrap_or_default();
        return available
            .iter()
            .zip(names)
            .map(|(id, n)| plain(id, n))
            .collect();
    }
    option("model")
        .map(|o| {
            values(o)
                .into_iter()
                .map(|(id, name)| plain(&id, name.as_deref()))
                .collect()
        })
        .unwrap_or_default()
}

/// Values of a select config option (`options[].value`).
pub(super) fn option_values(o: &Value) -> Vec<String> {
    o.get("options")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| s(m, "value").map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub fn split_command(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut started = false;
    for ch in cmd.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                started = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

pub(super) fn path_key(p: &str) -> String {
    let k = p.replace('\\', "/");
    if cfg!(windows) {
        k.to_lowercase()
    } else {
        k
    }
}

/// Drop `.` and resolve `..` lexically.
pub(super) fn lexical_clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

